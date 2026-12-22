//! What lies over the page: the open sheet, unsaved changes, and messages.

use super::GuesthouseView;
use crate::areas::{self, PageCx};
use crate::components::{BtnKind, DivWhenExt, large_btn, lifted};
use crate::model::{MachineVm, TabId, UiAction};
use crate::new_machine_modal::render_new_machine;
use crate::overview::render_log;
use crate::palette_sheet::render_palette;
use crate::report_modal::render_report;
use crate::sheet::render_confirm;
use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels, Stateful,
    StatefulInteractiveElement, Styled, div, px,
};

/// The palette hangs from the window's top, so that its field stays put.
const PALETTE_TOP: f32 = 44.0;
/// A message stands this far over the note of unsaved changes.
const NOTE_HEIGHT: f32 = 58.0;

/// Changes a page holds until they are saved, on the hosts that save a page at once (Windows).
struct Staged {
    say: String,
    save: &'static str,
    can: bool,
    action: UiAction,
}

fn staged_changes(tab: TabId, m: &MachineVm) -> Option<Staged> {
    let staged = |dirty: bool, saving: bool, can_edit: bool, action| {
        (dirty || saving).then(|| Staged {
            say: "Unsaved changes".into(),
            save: if saving { "Saving…" } else { "Save" },
            can: dirty && can_edit && !saving,
            action,
        })
    };
    match tab {
        TabId::Hardware => {
            let h = &m.hardware;
            let mut found = staged(h.dirty, h.saving, h.can_edit, UiAction::SaveHardware)?;
            if let Some(hint) = &h.apply_hint {
                found.say.clone_from(hint);
            }
            Some(found)
        }
        TabId::Network => {
            staged(m.network.dirty, m.network.saving, m.network.can_edit, UiAction::SaveNetwork)
        }
        TabId::Storage => {
            staged(m.storage.dirty, m.storage.saving, m.storage.can_edit, UiAction::SaveStorage)
        }
        _ => None,
    }
}

impl GuesthouseView {
    fn shown_staged(&self) -> Option<Staged> {
        let model = &self.model;
        if model.shows_all_machines() || model.settings.open || model.areas_only {
            return None;
        }
        model.current_machine().and_then(|m| staged_changes(model.shown_tab(), m))
    }

    /// How much higher a page with unsaved changes ends, so that its last row can be scrolled clear of
    /// their note.
    pub(super) fn under_note(&self) -> f32 {
        if self.shown_staged().is_some() { NOTE_HEIGHT } else { 0.0 }
    }

    /// The note of a page's unsaved changes, with what saves them and what drops them.
    pub(super) fn staged(&self, cx: &PageCx) -> Option<Div> {
        let staged = self.shown_staged()?;
        let p = cx.p;
        let note = div()
            .occlude()
            .max_w_full()
            .p(px(7.0))
            .pl(px(20.0))
            .rounded_full()
            .bg(p.modal_bg)
            .border_1()
            .border_color(p.border)
            .shadow(lifted(p))
            .flex()
            .items_center()
            .gap(px(16.0))
            .child(div().min_w_0().truncate().child(staged.say))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .gap(px(6.0))
                    .child(large_btn(
                        "staged-undo",
                        "Undo",
                        BtnKind::Secondary,
                        staged.can,
                        p,
                        cx.on(UiAction::UndoMachineSettings),
                    ))
                    .child(large_btn(
                        "staged-save",
                        staged.save,
                        BtnKind::Primary,
                        staged.can,
                        p,
                        cx.on(staged.action),
                    )),
            );
        Some(over_foot(cx.room.note()).child(note))
    }

    /// A message that goes by itself; a click sends it away.
    pub(super) fn toast(&self, cx: &PageCx) -> Option<Div> {
        let toast = self.model.toast.as_ref()?;
        let p = cx.p;
        let up = self.under_note();
        let message = div()
            .id("toast-banner")
            .occlude()
            .max_w(px(460.0))
            .px(px(20.0))
            .py(px(9.0))
            .rounded(px(20.0))
            .bg(p.modal_bg)
            .border_1()
            .border_color(p.border)
            .shadow(lifted(p))
            .font_weight(FontWeight::MEDIUM)
            .when(toast.is_error, |d| d.text_color(p.red))
            .on_click(cx.on(UiAction::DismissToast))
            .child(toast.message.clone());
        Some(over_foot(cx.room.note() + up).child(message))
    }

    /// The open sheet over the dimmed page. A click beside it closes it.
    pub(super) fn sheet(&self, corner: Pixels, cx: &PageCx) -> Option<Stateful<Div>> {
        let model = &self.model;
        let palette = model.dialog.is_none() && model.palette.open;
        let sheet = self.open_sheet(cx)?;
        let place = if palette { div().items_start().pt(px(PALETTE_TOP)) } else { div().items_center() };
        Some(
            place
                .id("modal-scrim")
                .absolute()
                .inset_0()
                .occlude()
                .when(corner > px(0.0), |s| s.rounded_b(corner))
                .bg(cx.p.modal_scrim)
                .flex()
                .justify_center()
                .on_click(cx.on(UiAction::CloseModal))
                .child(sheet),
        )
    }

    fn open_sheet(&self, cx: &PageCx) -> Option<AnyElement> {
        let model = &self.model;
        if let Some(dialog) = &model.dialog {
            return Some(render_confirm(dialog, cx).into_any_element());
        }
        if model.palette.open {
            return Some(render_palette(cx).into_any_element());
        }
        if model.new_machine.open {
            return Some(render_new_machine(cx).into_any_element());
        }
        if model.report.open {
            return Some(render_report(&model.report, cx).into_any_element());
        }
        if let Some(sheet) = areas::modal(model, cx) {
            return Some(sheet.into_any_element());
        }
        let m = model.current_machine().filter(|_| self.log_open)?;
        Some(render_log(m, cx).into_any_element())
    }
}

/// A line across the page's foot, `up` over it, with what is put in it in its middle.
fn over_foot(up: f32) -> Div {
    div().absolute().left(px(24.0)).right(px(24.0)).bottom(px(up)).flex().justify_center()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsaved_changes_show_on_their_own_page_only() {
        let mut m = MachineVm::default();
        m.hardware.dirty = true;
        m.hardware.can_edit = true;
        m.hardware.apply_hint = Some("Applies at the next start".into());
        let found = staged_changes(TabId::Hardware, &m).expect("the note");
        assert_eq!((found.say.as_str(), found.save, found.can), ("Applies at the next start", "Save", true));
        assert!(staged_changes(TabId::Network, &m).is_none());
        m.hardware.saving = true;
        assert!(!staged_changes(TabId::Hardware, &m).expect("the note").can);
    }
}
