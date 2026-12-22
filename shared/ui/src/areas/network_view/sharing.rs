//! What a machine shares with this computer: the clipboard and what is copied or dragged, and the folders,
//! with the Mac's own, who may write in them, and how a Linux guest reaches them.

use super::{act, button, on_mac, side_by_side, switch_row};
use crate::areas::PageCx;
use crate::areas::network::{NetworkAction, SharingVm, VirtioFsVm};
use crate::areas::rows::titled;
use crate::components::{BtnKind, Section, row_note, setting_row};
use gpui::{AnyElement, Div, FontWeight, IntoElement, ParentElement, Styled};

#[cfg(target_os = "macos")]
mod mac;

const VIRTIOFS_NOTE: &str = "The Linux guest needs the updated guesthouse-share.service.";
const PROJECT_WARNING: &str = "Turning this on reveals all hidden files and folders, including .env secrets \
    and .git. With write access, the guest can change Git configuration and hooks that may run code on your Mac.";

pub(super) fn sections(sharing: &SharingVm, cx: &PageCx) -> Vec<AnyElement> {
    let clipboard = clipboard(sharing, cx).map(IntoElement::into_any_element);
    let folder = folder(sharing, cx).map(IntoElement::into_any_element);
    clipboard.into_iter().chain(folder).collect()
}

/// What crosses between the two as it is copied or dragged.
fn clipboard(sharing: &SharingVm, cx: &PageCx) -> Option<Section> {
    let mut rows = Vec::new();
    if let Some(on) = sharing.clipboard {
        let line = if on_mac(cx) {
            "By default, guest apps can request Mac copies whenever this machine has focus."
        } else {
            "Copied text, both ways"
        };
        let words = ["network-clipboard", "Clipboard", line];
        rows.push(switch_row(words, on, true, NetworkAction::ToggleClipboard, cx));
        #[cfg(target_os = "macos")]
        if on_mac(cx) {
            rows.extend(mac::clipboard_rows(sharing, cx));
        }
    }
    if let Some(on) = sharing.drag_files {
        let words = ["network-drag-files", "Drag Files", "Both ways, as copies"];
        rows.push(switch_row(words, on, true, NetworkAction::ToggleDragFiles, cx));
    }
    let files = on_mac(cx) || sharing.drag_files.is_some();
    let title = if files { "Clipboard and Files" } else { "Clipboard" };
    (!rows.is_empty()).then(|| titled(cx, title, "").children(rows))
}

/// Where the guest finds what is shared, as the host says it. That can also be how it is going, as
/// while the drive connects.
fn place(sharing: &SharingVm) -> String {
    let place = &sharing.folder_place;
    format!("In the guest: {}", place.strip_suffix(" in the guest").unwrap_or(place))
}

/// The folder the machine is given, `None` for one that can have none.
fn folder(sharing: &SharingVm, cx: &PageCx) -> Option<Section> {
    let mut rows = Vec::new();
    #[cfg(target_os = "macos")]
    rows.extend(mac::folder_rows(sharing, cx));
    #[cfg(target_os = "macos")]
    let own_folder = !sharing.mac_folders.as_ref().is_some_and(|folders| folders.enabled);
    #[cfg(not(target_os = "macos"))]
    let own_folder = true;
    if own_folder && !sharing.folder.is_empty() {
        rows.push(folder_row(sharing, cx));
    }
    if sharing.has_folder {
        rows.push(read_only(sharing, cx));
    }
    #[cfg(target_os = "macos")]
    if on_mac(cx) {
        rows.extend(mac::drive_rows(sharing, cx));
    }
    if let Some(virtiofs) = &sharing.virtiofs {
        rows.extend(virtiofs_rows(sharing, virtiofs, cx));
    }
    (!rows.is_empty()).then(|| titled(cx, "Folders", "").children(rows))
}

fn folder_row(sharing: &SharingVm, cx: &PageCx) -> Div {
    let one = |id, label, action| button(id, label, BtnKind::Secondary, sharing.can_edit, act(action), cx);
    let choose = one("network-folder-choose", "Choose", NetworkAction::ChooseFolder);
    let clear = sharing.has_folder.then(|| one("network-folder-clear", "Clear", NetworkAction::ClearFolder));
    let words = if sharing.has_folder {
        format!("{}\n{}", sharing.folder, place(sharing))
    } else {
        sharing.folder.clone()
    };
    setting_row("Shared Folder", &words, side_by_side([choose].into_iter().chain(clear)), cx.p)
}

fn read_only(sharing: &SharingVm, cx: &PageCx) -> Div {
    let virtiofs = sharing.virtiofs.as_ref().filter(|v| v.on);
    let project = virtiofs.is_some_and(|v| v.project_files == Some(true));
    let line = match (project, virtiofs.is_some(), sharing.read_only) {
        (true, _, true) => "Turn off to let the guest change and delete project files on your Mac.",
        (true, _, false) => "The guest can change and delete project files on your Mac.",
        (false, true, true) => "Turn off to let all guest users change and delete files in this folder.",
        (false, true, false) => "All guest users can change and delete files in this folder.",
        (false, false, true) => "The guest can read the files in this folder.",
        (false, false, false) => "The guest can change and delete files in this folder.",
    };
    let words = ["network-read-only", "Read Only", line];
    switch_row(words, sharing.read_only, sharing.can_edit, NetworkAction::ToggleReadOnly, cx)
}

/// How a Linux guest reaches the folder, and what it sees of a project in it.
fn virtiofs_rows(sharing: &SharingVm, virtiofs: &VirtioFsVm, cx: &PageCx) -> Vec<Div> {
    let writes = !sharing.read_only || virtiofs.project_files == Some(true);
    let line = match (virtiofs.on, virtiofs.can_toggle) {
        (true, true) if writes => {
            "Choosing a folder or returning to 9p turns Read Only on and Project Files off."
        }
        (_, true) => "Applies on the next boot.",
        (true, false) => "Shut down the machine to change the shared folder transport.",
        (false, false) => "Shut down the VM and turn on Read Only to enable VirtIO-FS.",
    };
    let line = format!("{line} {VIRTIOFS_NOTE}");
    let words = ["network-virtiofs", "VirtIO-FS (Experimental)", &line];
    let mut rows =
        vec![switch_row(words, virtiofs.on, virtiofs.can_toggle, NetworkAction::ToggleVirtioFs, cx)];
    if let Some(on) = virtiofs.project_files {
        let line = if sharing.can_edit {
            "Linux sees UID 1000 as owner. It can change guest permissions and file times. Mac permissions \
             stay the same."
        } else {
            "Shut down the machine to change Project Files."
        };
        let words = ["network-project-files", "Project Files", line];
        rows.push(switch_row(words, on, sharing.can_edit, NetworkAction::ToggleProjectFiles, cx));
        rows.push(row_note(PROJECT_WARNING, cx.p).text_color(cx.p.red).font_weight(FontWeight::MEDIUM));
    }
    rows
}
