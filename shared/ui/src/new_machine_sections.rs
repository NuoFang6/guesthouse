//! The Windows app's New Machine below its first section: the drives to start from, the hardware, the
//! network and the shared folder, what happens then, and how far the machine is made.

use crate::areas::PageCx;
use crate::areas::new_machine_view::parts::{
    Number, dotted, lead, number_row, path_row, progress, switch_row,
};
use crate::areas::rows::section_line;
use crate::components::{Section, notice_banner, section, setting_block};
use crate::model::{DriveOptionVm, NewMachineVm, UiAction, about_native};
use crate::new_machine_modal::{browse, choice, field};
use crate::text_input::TextFieldId;
use gpui::{
    Div, InteractiveElement, ParentElement, ScrollHandle, StatefulInteractiveElement, Styled, div, px,
};
use std::cell::RefCell;

/// The least and the most of each number, and its step.
const MEMORY_GB: (u32, u32, i32) = (2, 128, 2);
const CPUS: (u32, u32, i32) = (1, 32, 1);
const DISK_GB: (u32, u32, i32) = (24, 1024, 16);
/// The log of a machine being made.
const LOG: f32 = 118.0;

/// The partitions a machine can start from in place, a section for each of this PC's drives.
pub(crate) fn drive_sections(nm: &NewMachineVm, cx: &PageCx) -> Vec<Div> {
    let p = cx.p;
    let whole = || div().w_full().flex_shrink_0();
    let mut out = vec![whole().child(notice_banner(&cx.model.host.drive_note, false, p))];
    if nm.drives_loading {
        out.push(lead("Looking at this PC's drives…", cx));
    } else if let Some(why) = &nm.drives_error {
        out.push(whole().child(notice_banner(why, true, p)));
    } else if nm.drive_options.is_empty() {
        out.push(lead("No eligible physical drives detected.", cx));
    } else {
        out.extend(nm.drive_options.iter().map(|drive| whole().child(drive_section(drive, nm.creating, cx))));
    }
    out
}

/// A drive, and a switch for each partition that nothing uses.
fn drive_section(vm: &DriveOptionVm, creating: bool, cx: &PageCx) -> Section {
    let rows = section(&vm.label, cx.p).note(vm.checked_note.as_deref().unwrap_or_default());
    if vm.is_windows_drive {
        return rows.child(section_line(cx, &cx.model.host.system_drive_note, false));
    }
    let drive = vm.drive;
    rows.children(vm.partitions.iter().map(|part| {
        let partition = part.number;
        let action = UiAction::ToggleNewDrivePartition { drive, partition, selected: !part.selected };
        let state = (part.selected, !part.mounted && !creating);
        switch_row(format!("nm-part-{drive}-{partition}"), (&part.label, ""), state, action, None, cx)
    }))
}

/// A row for a number between a least and a most that waits while a machine is being made.
fn number(
    (id, title, about): (&str, &str, &str),
    now: u32,
    unit: &str,
    (least, most, step): (u32, u32, i32),
    action: fn(i32) -> UiAction,
    cx: &PageCx,
) -> Div {
    let idle = !cx.model.new_machine.creating;
    let number = Number {
        id,
        title,
        about,
        value: format!("{now} {unit}"),
        can_less: idle && now > least,
        can_more: idle && now < most,
        less: action(-step),
        more: action(step),
    };
    number_row(number, cx)
}

/// Memory, processors, the disk, the graphics card, the TPM and what runs it.
pub(crate) fn hardware(nm: &NewMachineVm, cx: &PageCx) -> Section {
    let memory = ("nm-mem", "Memory", "RAM for this machine.");
    let cpus = ("nm-cpu", "Processors", "Virtual CPU cores.");
    let mut rows = section("Hardware", cx.p)
        .child(number(memory, nm.memory_gb, "GB", MEMORY_GB, UiAction::DeltaNewMemory, cx))
        .child(number(cpus, nm.cpus, "vCPU", CPUS, UiAction::DeltaNewCpu, cx));
    if !nm.drive_mode {
        let disk = ("nm-disk", "Disk", "The most it can hold. Its file grows as it fills.");
        rows = rows.child(number(disk, nm.disk_gb, "GB", DISK_GB, UiAction::DeltaNewDisk, cx));
    }
    let cards = choice("nm-card", &nm.cards, nm.card_index, UiAction::SelectNewCard, cx);
    let about = nm.card_note.as_deref().unwrap_or("Shared with the machine through GPU-PV when it starts.");
    rows = rows.child(setting_block("Graphics Card", about, cards, cx.p));
    if nm.is_windows && !nm.drive_mode {
        let words = ("TPM 2.0", "A virtual Trusted Platform Module, for Windows 11.");
        rows =
            rows.child(switch_row("nm-tpm", words, (nm.tpm, !nm.creating), UiAction::ToggleNewTpm, None, cx));
    }
    if nm.show_native {
        let about = about_native(nm.native_refused.as_deref(), false);
        let words = ("Native Backend (Experimental)", about.as_str());
        let state = (nm.native, nm.can_change_native);
        rows = rows.child(switch_row("nm-native", words, state, UiAction::ToggleNewNative, None, cx));
    }
    rows
}

/// The network, and the folder to share from the start.
pub(crate) fn network(nm: &NewMachineVm, cx: &PageCx) -> Section {
    let words = ("Network", "Connects the machine when it starts.");
    let rows = section("Network and Sharing", cx.p).child(switch_row(
        "nm-net",
        words,
        (nm.network, !nm.creating),
        UiAction::ToggleNewNetwork,
        None,
        cx,
    ));
    if nm.drive_mode {
        return rows;
    }
    let hint = "Folder on this PC to share with the machine…";
    let path = field("nm-share-input", TextFieldId::NewMachineShareFolder, &nm.share_folder, hint, cx);
    let look = browse("nm-browse-share", UiAction::BrowseNewShareFolder, cx);
    let words = ("Read-Only Share", "The machine can't write to the shared folder.");
    rows.child(path_row("Shared Folder", "Optional.", path, look, cx)).child(switch_row(
        "nm-share-ro",
        words,
        (nm.share_read_only, !nm.creating),
        UiAction::ToggleNewShareReadOnly,
        None,
        cx,
    ))
}

/// What making the machine does, in plain words.
pub(crate) fn what_happens(nm: &NewMachineVm, cx: &PageCx) -> Option<Section> {
    (!nm.plan_lines.is_empty()).then(|| section("What Happens", cx.p).child(dotted(&nm.plan_lines, cx.p)))
}

thread_local! {
    /// Where the log is scrolled to, and how many lines it had when it was last drawn.
    static LOG_AT: RefCell<(usize, ScrollHandle)> = RefCell::new((0, ScrollHandle::new()));
}

/// The log's scroll, moved to its end when it has a new line.
fn log_scroll(lines: usize) -> ScrollHandle {
    LOG_AT.with_borrow_mut(|(drawn, handle)| {
        if *drawn != lines {
            *drawn = lines;
            handle.scroll_to_bottom();
        }
        handle.clone()
    })
}

/// How far the machine is made, and why it wasn't. It stays over the buttons, whatever part of the form
/// is in view.
pub(crate) fn making(nm: &NewMachineVm, cx: &PageCx) -> Option<Div> {
    let p = cx.p;
    let download = nm.download_label.as_ref().map(|what| {
        let percent = nm.download_pct.map(|percent| format!("{percent}%"));
        div()
            .w_full()
            .px(px(6.0))
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(12.0))
                    .child(div().min_w_0().child(what.clone()))
                    .children(percent.map(|percent| div().text_color(p.muted).child(percent))),
            )
            .children(nm.download_pct.map(|percent| progress(f32::from(percent) / 100.0, p)))
    });
    let log = (!nm.making_lines.is_empty()).then(|| {
        div()
            .id("nm-making-log")
            .track_scroll(&log_scroll(nm.making_lines.len()))
            .w_full()
            .max_h(px(LOG))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .rounded(px(14.0))
            .bg(p.surface0)
            .px(px(15.0))
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .text_size(px(12.5))
            .text_color(p.subtext)
            .children(
                nm.making_lines
                    .iter()
                    .map(|line| div().flex_shrink_0().w_full().min_w_0().child(line.clone())),
            )
    });
    let error = nm.error.as_ref().map(|why| notice_banner(why, true, p));
    (download.is_some() || log.is_some() || error.is_some()).then(|| {
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .children(download)
            .children(log)
            .children(error)
    })
}
