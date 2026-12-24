//! The Windows app's Hardware page: memory and processors, the graphics card, and what the machine's
//! firmware has. What is changed here waits in the window's note of unsaved changes, which saves it.

use crate::areas::PageCx;
use crate::components::{
    BtnKind, Section, clickable_btn, notice_banner, section, segmented, setting_block, setting_row, stepper,
    toggle_switch,
};
use crate::model::{HardwareDraftVm, MachineVm, PlatformVm, UiAction};
use crate::tabs::{page_column, start};
use gpui::{AnyElement, Div, IntoElement, ParentElement};

/// Draws the Hardware page.
pub(crate) fn render_hardware(m: &MachineVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let hw = &m.hardware;
    // Beside changes the hint is why the service refused them, which the note at the page's foot has
    // no room to say in full. Otherwise it is why nothing here can be changed now.
    let (refused, locked) = match &hw.apply_hint {
        Some(hint) if hw.dirty => (Some(hint), ""),
        hint => (None, hint.as_deref().unwrap_or_default()),
    };
    page_column()
        .children(refused.map(|why| notice_banner(why, false, p)))
        .child(processor(hw, locked, cx))
        .child(graphics(hw, cx))
        .children(hw.show_tpm.then(|| security(hw, cx)))
}

fn switch(
    id: &'static str,
    (title, about): (&str, &str),
    now: bool,
    action: UiAction,
    hw: &HardwareDraftVm,
    cx: &PageCx,
) -> Div {
    let p = cx.p;
    let control = toggle_switch(id, now, hw.can_edit, p, cx.on(action));
    setting_row(title, about, control.into_any_element(), p)
}

fn processor(hw: &HardwareDraftVm, locked: &str, cx: &PageCx) -> Section {
    let p = cx.p;
    let step = |id: &str, value: String, now, (least, most), change: fn(i32) -> UiAction| -> AnyElement {
        stepper(
            id,
            &value,
            hw.can_edit && now > least,
            hw.can_edit && now < most,
            p,
            cx.on(change(-1)),
            cx.on(change(1)),
        )
        .into_any_element()
    };
    let memory = step(
        "hw-mem",
        format!("{} GB", hw.memory_gb),
        hw.memory_gb,
        (hw.memory_min_gb, hw.memory_max_gb),
        UiAction::HardwareDeltaMemory,
    );
    let cpus = step(
        "hw-cpu",
        format!("{} vCPUs", hw.cpus),
        hw.cpus,
        (hw.cpus_min, hw.cpus_max),
        UiAction::HardwareDeltaCpu,
    );
    section("Processor and Memory", p)
        .note(locked)
        .child(setting_row(
            "Memory",
            &format!("From {} to {} GB", hw.memory_min_gb, hw.memory_max_gb),
            memory,
            p,
        ))
        .child(setting_row("Processors", &format!("From {} to {} vCPUs", hw.cpus_min, hw.cpus_max), cpus, p))
        .child(switch(
            "hw-nested",
            (
                "Nested Virtualization",
                "Lets the machine run hypervisors or WSL2 of its own, if this CPU can.",
            ),
            hw.nested_virtualization,
            UiAction::HardwareToggleNested,
            hw,
            cx,
        ))
        .children(hw.show_native.then(|| native(hw, cx)))
        .children(hw.platform.as_ref().map(|platform| platform_row(platform, cx)))
        .children((hw.show_native && hw.native).then(|| {
            switch(
                "hw-camera",
                (
                    "Camera",
                    "Gives the machine what this PC's camera sees, and only while a program in it uses the camera. \
                     Such a program can film without asking you here.",
                ),
                hw.camera,
                UiAction::HardwareToggleCamera,
                hw,
                cx,
            )
        }))
}

fn native(hw: &HardwareDraftVm, cx: &PageCx) -> Div {
    let action = cx.on(UiAction::HardwareToggleNative);
    let control = toggle_switch("hw-native", hw.native, hw.can_change_native, cx.p, action);
    setting_row("Native Backend (Experimental)", &hw.about_native(), control.into_any_element(), cx.p)
}

fn platform_row(platform: &PlatformVm, cx: &PageCx) -> Div {
    let action = cx.on(platform.action.clone());
    let button =
        clickable_btn("hw-platform", &platform.button, BtnKind::Primary, platform.can_press, cx.p, action);
    setting_row("Windows Hypervisor Platform", &platform.about, button.into_any_element(), cx.p)
}

fn graphics(hw: &HardwareDraftVm, cx: &PageCx) -> Section {
    let p = cx.p;
    let chosen = hw.gpu_modes.iter().position(|mode| *mode == hw.gpu_mode);
    let modes = segmented("hw-gpu", &hw.gpu_modes, chosen, hw.can_edit, p, |n| {
        cx.on(UiAction::HardwareSelectGpuMode(hw.gpu_modes[n].clone()))
    });
    let about = hw.card_note.as_deref().unwrap_or(&hw.gpu_name);
    section("Graphics", p)
        // As many choices as this PC has cards, so they go under the words.
        .child(setting_block("Graphics Acceleration", about, start(modes), p))
        .children(hw.show_dlss.then(|| {
            switch(
                "hw-dlss",
                ("DLSS / NVAPI Wrapper", "Exposes DLSS and NVIDIA APIs inside supported Windows guests."),
                hw.dlss,
                UiAction::HardwareToggleDlss,
                hw,
                cx,
            )
        }))
}

fn security(hw: &HardwareDraftVm, cx: &PageCx) -> Section {
    let p = cx.p;
    section("Security", p).child(switch(
        "hw-tpm",
        ("Virtual TPM 2.0", "The Trusted Platform Module that Windows 11 and BitLocker require."),
        hw.tpm,
        UiAction::HardwareToggleTpm,
        hw,
        cx,
    ))
}
