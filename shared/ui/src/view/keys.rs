//! The window's keys: the palette's, an open menu's, the host's own, and a text field's.

use super::GuesthouseView;
use super::layers::{Layer, top};
use crate::areas;
use crate::fields;
use crate::line_edit::{EditMods, KeyEditOutcome};
use crate::local::{Local, MenuKind};
use crate::menu;
use crate::model::{AppModel, UiAction};
use gpui::{Context, KeyDownEvent, Window};

impl GuesthouseView {
    /// The keys of an open menu. True if this was one of them.
    fn menu_key(&mut self, kind: MenuKind, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Which of Light and Dark the app's menu offers changes no entry's place.
        let entries = menu::entries(kind, &self.model, false);
        self.menu_at = match key {
            "down" => menu::step(&entries, self.menu_at, 1),
            "up" => menu::step(&entries, self.menu_at, -1),
            "home" => menu::step(&entries, None, 1),
            "end" => menu::step(&entries, None, -1),
            "escape" => {
                self.change(Local::CloseMenu, cx);
                return true;
            }
            "enter" | "space" => {
                let dark = self.is_dark(window);
                let acts = self.menu_at.and_then(|at| {
                    let entry = menu::entries(kind, &self.model, dark).into_iter().nth(at)?;
                    entry.enabled.then_some(entry.acts)
                });
                if let Some(acts) = acts {
                    self.change(Local::CloseMenu, cx);
                    self.perform(&acts, window, cx);
                }
                return true;
            }
            _ => return false,
        };
        if let Some(at) = self.menu_at {
            self.show_entry(&entries, at);
        }
        cx.notify();
        true
    }

    pub(super) fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let m = &event.keystroke.modifiers;
        let primary = if cfg!(target_os = "macos") { m.platform } else { m.control };
        let mods = EditMods { ctrl: primary, shift: m.shift, alt: m.alt };

        if !mods.ctrl
            && let Some(kind) = self.open_menu()
            && self.menu_key(kind, key, window, cx)
        {
            cx.stop_propagation();
            return;
        }

        // Ctrl+K (or Cmd+K on macOS) opens the palette, and closes it again.
        if mods.ctrl && !mods.alt && key == "k" {
            let open = top(&self.model) == Layer::Palette;
            let action = if open { UiAction::CloseModal } else { UiAction::OpenPalette };
            self.emit_action(action, window, cx);
            cx.stop_propagation();
            return;
        }

        // The host's own keys, where it has them (the Linux app's Ctrl+N, Ctrl+comma, Ctrl+Q, Ctrl+?).
        if let Some(action) = areas::dialogs::key(&self.model, key, mods.ctrl, mods.alt) {
            self.close_menu();
            self.emit_action(action, window, cx);
            cx.stop_propagation();
            return;
        }

        if cfg!(target_os = "macos")
            && mods.ctrl
            && !mods.alt
            && !self.sheet_open()
            && let Some(action) = machine_key(&self.model, key, mods.shift)
        {
            self.close_menu();
            self.emit_action(action, window, cx);
            cx.stop_propagation();
            return;
        }

        if top(&self.model) == Layer::Palette && matches!(key, "up" | "down" | "enter") {
            let action = match key {
                "up" => UiAction::PaletteMove(-1),
                "down" => UiAction::PaletteMove(1),
                _ => UiAction::PaletteRunSelected,
            };
            self.emit_action(action, window, cx);
            cx.stop_propagation();
            return;
        }

        let Some(field) = self.active_field else {
            if key == "escape" {
                self.emit_action(UiAction::CloseModal, window, cx);
            }
            return;
        };
        // Editing keys are handled here and go no further. A printable key goes on to the
        // platform, which hands its text (or an input method's) to the input handler.
        match self.edit.key(key, mods) {
            KeyEditOutcome::Ignored => return,
            KeyEditOutcome::Changed => self.commit_edit(cx),
            KeyEditOutcome::Moved => cx.notify(),
            // A secret never leaves its field.
            KeyEditOutcome::Copy(_) | KeyEditOutcome::Cut(_) if areas::is_secret(field) => {}
            KeyEditOutcome::Copy(text) => {
                if !text.is_empty() {
                    self.copy_text(text, window, cx);
                }
            }
            KeyEditOutcome::Cut(text) => {
                self.copy_text(text, window, cx);
                self.commit_edit(cx);
            }
            KeyEditOutcome::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.edit.insert(&text);
                    self.commit_edit(cx);
                }
            }
            KeyEditOutcome::Submit => {
                if let Some(action) = fields::submit(field) {
                    self.emit_action(action, window, cx);
                }
            }
            KeyEditOutcome::Escape => self.emit_action(UiAction::CloseModal, window, cx),
        }
        cx.stop_propagation();
    }
}

/// The Mac app's keys for the selected machine: Cmd+Return starts it, Cmd+Shift+O opens its screen,
/// and Cmd+1 and on show its pages, in the title bar's order.
fn machine_key(model: &AppModel, key: &str, shift: bool) -> Option<UiAction> {
    let m = model.current_machine()?;
    match key {
        "enter" if !shift && m.can_start => Some(UiAction::StartMachine(m.key().to_owned())),
        "o" if shift && m.can_screen => Some(UiAction::OpenScreen(m.key().to_owned())),
        _ if !shift && m.install_view.is_none() => {
            let nth = key.parse::<usize>().ok()?.checked_sub(1)?;
            model.tabs().get(nth).copied().map(UiAction::SelectTab)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MachineVm, TabId};

    #[test]
    fn the_macs_keys_do_what_the_selected_machine_can() {
        let mut m = MachineVm { id: "a".into(), can_start: true, ..MachineVm::default() };
        let start = UiAction::StartMachine(m.key().to_owned());
        let screen = UiAction::OpenScreen(m.key().to_owned());
        let mut model = AppModel { machines: vec![m.clone()], ..AppModel::default() };
        assert_eq!(machine_key(&model, "enter", false), Some(start));
        assert_eq!(machine_key(&model, "o", true), None, "it is off");
        assert_eq!(machine_key(&model, "1", false), Some(UiAction::SelectTab(TabId::ALL[0])));
        assert_eq!(machine_key(&model, "0", false), None);
        assert_eq!(machine_key(&model, "9", false), None, "there is no ninth page");
        (m.can_start, m.can_screen) = (false, true);
        model.machines = vec![m];
        assert_eq!(machine_key(&model, "enter", false), None);
        assert_eq!(machine_key(&model, "o", true), Some(screen));
        assert_eq!(machine_key(&AppModel::default(), "enter", false), None);
    }
}
