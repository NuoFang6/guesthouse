//! The window's root view: the model it shows, what is typed and not yet sent, and what only the
//! window knows (`local.rs`). It is drawn in `render.rs`, `page.rs` and `overlays.rs`, and its keys
//! are in `keys.rs`.

mod keys;
pub(crate) mod layers;
mod overlays;
mod page;
mod paths;
mod render;
pub(crate) mod reveal;

use crate::areas::storage::StorageAsk;
use crate::areas::storage_view;
use crate::color_picker::Picker;
use crate::fields;
use crate::line_edit::LineEdit;
use crate::local::{Act, Filter, Local, MenuKind};
use crate::menu;
use crate::model::{AppModel, UiAction};
use crate::overview::log_opened;
use crate::preview_release::{self, DrawnPreviews};
use crate::text_field::FieldLayout;
use crate::text_input::TextFieldId;
use crate::theme::{BackdropMode, CustomThemeColors};
use crate::window_buttons::ButtonLayout;
use gpui::{ClipboardItem, Context, FocusHandle, Focusable, Point, ScrollHandle, Window};
use layers::{Layer, can_type_in, has_sheet, layer_of, new_question, top};
use paths::parent_of;
use reveal::Question;
use std::sync::Arc;

/// The application id of the Linux screens' windows, which a token names.
#[cfg(target_os = "linux")]
const SCREEN_APP_ID: &str = "io.github.xnixy.Guesthouse.Screen";
/// How long the window takes no clicks once a question went away by itself: about as long as a hand that
/// was on its way to a button needs to stop.
const SETTLES_IN: std::time::Duration = std::time::Duration::from_millis(700);

/// The window's content, for as long as the window is open.
pub struct GuesthouseView {
    pub(crate) model: AppModel,
    pub(crate) on_action: Arc<dyn Fn(UiAction) + Send + Sync>,
    pub(crate) focus_handle: FocusHandle,
    /// The field with the caret, and its line as it stands.
    pub(crate) active_field: Option<TextFieldId>,
    pub(crate) edit: LineEdit,
    /// The line was typed in since the field was focused: it, not the host's value, is the text.
    pub(crate) dirty: bool,
    /// Where the line was last drawn, for the input method and the mouse (`text_field.rs`).
    pub(crate) field_layout: Option<FieldLayout>,
    pub(crate) dragging: bool,
    last_backdrop: BackdropMode,
    /// The compositor says it blurs what is behind the window. Frosted Glass and Subtle are drawn as
    /// chosen either way (a desktop can blur without saying so); without it the Settings page says
    /// where blur comes from.
    pub(crate) blur: bool,
    #[cfg(target_os = "macos")]
    pub(crate) on_backdrop: Option<Arc<dyn Fn(BackdropMode) + Send + Sync>>,
    /// Tokens for the screens the window opens to come forward with (`activation.rs`).
    #[cfg(target_os = "linux")]
    activation: crate::activation::ActivationAsk,
    /// The titlebar's buttons by the desktop's layout; `None` until it is known (Linux).
    pub(crate) buttons: Option<ButtonLayout>,
    /// The last `PathRequest` a chooser was opened for.
    path_asked: Option<u64>,
    /// The page's scroll, moved to its end when the host changes `AppModel::page_to_end`.
    page_scroll: ScrollHandle,
    palette_scroll: ScrollHandle,
    menu_scroll: ScrollHandle,
    bar_scroll: ScrollHandle,
    /// The machine the bar was last scrolled to, by its place there, and how wide the window was.
    bar_at: Option<(usize, f32)>,
    /// The question on the page, which is brought into sight when it opens.
    question: Question,
    /// The screen previews drawn, let go of in GPUI when the host replaces them (`preview_release.rs`).
    previews: DrawnPreviews,
    /// Which machines All Machines shows.
    filter: Filter,
    /// The open menu that is the window's own; the app's is the model's (`more_menu_open`).
    menu: Option<MenuKind>,
    /// The entry of the open menu the arrow keys are on.
    menu_at: Option<usize>,
    /// The custom colour being picked, while its menu is open.
    picker: Option<Picker>,
    /// The machine's Activity Log is open.
    log_open: bool,
    /// The custom theme's colours as each last was one, for while another is half typed.
    good_colors: CustomThemeColors,
    /// The open question was answered here, so it is the user who ends it.
    answered: bool,
    /// Questions that went away by themselves a moment ago (`settle`).
    settling: usize,
}

impl GuesthouseView {
    /// Creates the view bound to an initial `AppModel` and action sink.
    pub fn new(
        initial: AppModel,
        on_action: Arc<dyn Fn(UiAction) + Send + Sync>,
        cx: &mut Context<Self>,
    ) -> Self {
        let asked = initial.path_request.clone();
        let last_backdrop = initial.backdrop;
        let good_colors = initial.custom_theme.or_last(&CustomThemeColors::default());
        let mut view = Self {
            model: initial,
            on_action,
            focus_handle: cx.focus_handle(),
            active_field: None,
            edit: LineEdit::default(),
            dirty: false,
            field_layout: None,
            dragging: false,
            last_backdrop,
            blur: true,
            #[cfg(target_os = "macos")]
            on_backdrop: None,
            #[cfg(target_os = "linux")]
            activation: Default::default(),
            buttons: if cfg!(windows) {
                Some(ButtonLayout::default())
            } else if cfg!(target_os = "macos") {
                Some(ButtonLayout { left: Vec::new(), right: Vec::new() })
            } else {
                None
            },
            path_asked: None,
            page_scroll: ScrollHandle::new(),
            palette_scroll: ScrollHandle::new(),
            menu_scroll: ScrollHandle::new(),
            bar_scroll: ScrollHandle::new(),
            bar_at: None,
            question: Question::default(),
            previews: DrawnPreviews::default(),
            filter: Filter::default(),
            menu: None,
            menu_at: None,
            picker: None,
            log_open: false,
            good_colors,
            answered: false,
            settling: 0,
        };
        if let Some(request) = asked {
            view.path_asked = Some(request.id);
            view.choose_paths(request, None, cx);
        }
        view
    }

    /// Replaces the displayed snapshot while preserving in-progress text field buffers.
    /// Returns `true` when the displayed model or active text editor changed and needs a redraw.
    pub fn apply_model(&mut self, next: AppModel, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut next = self.tidy_model(next);
        if next.should_close {
            window.remove_window();
            #[cfg(target_os = "macos")]
            cx.quit();
            return false;
        }
        let prev_active_field = self.active_field;
        let prev_edit_text = self.active_field.map(|_| self.edit.text.clone());

        if next.attention != self.model.attention {
            self.come_forward(next.attention_token.as_deref(), window);
        }
        if next.settings.open != self.model.settings.open
            || next.active_tab != self.model.active_tab
            || next.selected_machine != self.model.selected_machine
            || next.all_machines != self.model.all_machines
        {
            self.page_turned();
        }
        if has_sheet(&next) && !has_sheet(&self.model) {
            // A menu would lie over it, and take its keys.
            self.drop_menu();
        }
        if next.more_menu_open && !self.model.more_menu_open {
            self.menu_scroll.set_offset(Point::default());
        }
        if next.palette.open && !self.model.palette.open {
            self.palette_scroll.set_offset(Point::default());
        }
        // The arrow keys can choose an entry that is out of sight.
        if next.palette.open && next.palette.selected != self.model.palette.selected {
            show_child(&self.palette_scroll, next.palette.selected, next.palette.entries.len());
        }
        if self.model.dialog.is_some() && new_question(&self.model, &next) && !self.answered {
            self.settle(cx);
        }
        if next.dialog.is_none() || (self.model.dialog.is_some() && new_question(&self.model, &next)) {
            self.answered = false;
        }
        let question = shown_question(&next);
        self.question.hear(storage_view::asked(shown_question(&self.model), question));
        if question.is_none() {
            self.question.forget();
        }
        if next.page_to_end != self.model.page_to_end {
            self.page_scroll.scroll_to_bottom();
        }
        if next.backdrop != self.last_backdrop {
            self.last_backdrop = next.backdrop;
            let shown = self.shown(next.backdrop);
            window.set_background_appearance(crate::theme::window_background(shown));
            #[cfg(target_os = "macos")]
            if let Some(cb) = &self.on_backdrop {
                cb(shown);
            }
        }

        // The host can also change the selection, for example when it removes a machine. And what comes
        // over a field covers it: it would be typed in unseen, and Enter would send it.
        if self.active_field.is_some_and(|field| {
            !can_type_in(&next, field) || !fields::still_shown(&self.model, &next, field)
        }) {
            self.end_edit();
        }
        // Keep a draft until the field loses the caret or the host takes over after a rename.
        if let Some(field) = self.active_field {
            if self.dirty {
                fields::write(&mut next, field, self.edit.text.clone());
            } else if self.edit.marked.is_none() {
                self.edit.set_text(fields::read(&next, field));
            }
        }

        // A colour under the pointer is not the host's yet.
        if let Some(picker) = self.picker.filter(|picker| picker.is_held()) {
            fields::write(&mut next, picker.field, picker.hex());
        }

        match top(&next) {
            // Also when a question over it was answered. It has the caret for as long as it's on top.
            Layer::Palette => {
                self.start_edit(TextFieldId::PaletteSearch, next.palette.query.clone());
            }
            Layer::NewMachine if !self.model.new_machine.open => {
                self.start_edit(TextFieldId::NewMachineName, next.new_machine.name.clone());
            }
            _ => {}
        }

        if let Some(request) = &next.path_request
            && self.path_asked != Some(request.id)
        {
            self.path_asked = Some(request.id);
            self.choose_paths(request.clone(), parent_of(window), cx);
        }

        for image in self.previews.take_gone(&next) {
            preview_release::release(image, window, cx);
        }

        let edit_changed = self.active_field != prev_active_field
            || prev_edit_text.as_deref() != self.active_field.map(|_| self.edit.text.as_str());
        if next == self.model && !edit_changed {
            return false;
        }
        self.model = next;
        true
    }

    /// Puts `text` on the clipboard. GPUI sets it with the serial of the latest press, a click's too.
    pub(crate) fn copy_text(&mut self, text: String, _window: &mut Window, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// The backdrop as drawn: the chosen one, always.
    pub(crate) fn shown(&self, backdrop: BackdropMode) -> BackdropMode {
        backdrop
    }

    /// Takes the host's model, less the note about blur where the compositor says it blurs.
    pub(crate) fn tidy_model(&self, mut next: AppModel) -> AppModel {
        if self.blur {
            next.host.backdrop_note = None;
        }
        next
    }

    /// Gives `field` the caret, at the end of its value in `model`. Nothing if it has it already.
    pub(crate) fn start_edit(&mut self, field: TextFieldId, value: String) {
        if self.active_field == Some(field) {
            return;
        }
        self.active_field = Some(field);
        self.edit = LineEdit::new(value);
        self.dirty = false;
        self.field_layout = None;
    }

    fn end_edit(&mut self) {
        self.active_field = None;
        self.edit = LineEdit::default();
        self.dirty = false;
        self.field_layout = None;
    }

    /// The line changed for good (not while composing): the model keeps it and the host hears it.
    pub(crate) fn commit_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(field) = self.active_field {
            self.dirty = true;
            if field == TextFieldId::PaletteSearch {
                // What matches is another list, whose first entry is chosen.
                self.palette_scroll.set_offset(Point::default());
            }
            let value = self.edit.text.clone();
            fields::write(&mut self.model, field, value.clone());
            (self.on_action)(UiAction::TextChanged { field, value });
        }
        cx.notify();
    }

    /// Asks the desktop to bring the window forward: with `token` where the desktop gave one
    /// (`AppModel::attention_token`), else with GPUI's own ask, which Wayland's desktops answer only by
    /// marking the window as wanting attention.
    fn come_forward(&mut self, token: Option<&str>, window: &mut Window) {
        #[cfg(target_os = "linux")]
        if let Some(token) = token
            && self.activation.activate(window, token)
        {
            return;
        }
        let _ = token;
        window.activate_window();
    }

    /// Whichever menu is open.
    fn open_menu(&self) -> Option<MenuKind> {
        if self.model.more_menu_open { Some(MenuKind::App) } else { self.menu }
    }

    /// A different page shows. It starts at its top, and what was open on the last one is not on it:
    /// a menu, a machine's log, and the caret in one of its fields.
    fn page_turned(&mut self) {
        self.page_scroll.set_offset(Point::default());
        self.question.forget();
        self.drop_menu();
        self.log_open = false;
        if self.active_field.is_some_and(|field| layer_of(field) == Layer::Page) {
            self.end_edit();
        }
    }

    /// A machine's page was asked for, or `all` of them: Settings and an open menu make way for it.
    fn leave_for(&mut self, all: bool, cx: &mut Context<Self>) {
        self.model.all_machines = all;
        self.model.more_menu_open = false;
        // The host closes Settings with the choice itself.
        self.model.settings.open = false;
        self.page_turned();
        cx.notify();
    }

    /// Does what a control asks, in its order.
    fn perform(&mut self, acts: &[Act], window: &mut Window, cx: &mut Context<Self>) {
        for act in acts {
            match act {
                Act::Send(action) => self.emit_action(action.clone(), window, cx),
                Act::Window(change) => self.change(*change, cx),
            }
        }
    }

    /// Changes what only the window knows.
    fn change(&mut self, change: Local, cx: &mut Context<Self>) {
        match change {
            Local::Menu(kind) => {
                let opens = self.open_menu() != Some(kind);
                self.close_menu();
                match kind {
                    MenuKind::App if opens => {
                        self.model.more_menu_open = true;
                        (self.on_action)(UiAction::ToggleMoreMenu);
                    }
                    kind if opens => self.menu = Some(kind),
                    _ => {}
                }
                if opens {
                    self.menu_opened(kind);
                }
            }
            Local::CloseMenu => self.close_menu(),
            Local::Log(open) => {
                self.log_open = open;
                log_opened();
            }
            Local::Filter(filter) => self.filter = filter,
            Local::Picker(picker) => {
                self.close_menu();
                self.end_edit();
                self.menu = Some(MenuKind::Color);
                self.picker = Some(picker);
            }
            Local::Pick(picker) => {
                self.picker = Some(picker);
                fields::write(&mut self.model, picker.field, picker.hex());
            }
            Local::Picked => {
                if let Some(picker) = self.picker.as_mut().filter(|picker| picker.is_held()) {
                    *picker = picker.let_go();
                    let (field, value) = (picker.field, picker.hex());
                    (self.on_action)(UiAction::TextChanged { field, value });
                }
            }
        }
        cx.notify();
    }

    /// Whether a sheet is over the page.
    fn sheet_open(&self) -> bool {
        self.log_open || has_sheet(&self.model)
    }

    /// Closes the open sheet, or Settings when none is over the page, ahead of the host's own model.
    /// Only the one on top goes, as with the host.
    fn close_top(&mut self) {
        let model = &mut self.model;
        match top(model) {
            Layer::Question => model.dialog = None,
            Layer::Palette => model.palette.open = false,
            Layer::NewMachine => model.new_machine.open = false,
            Layer::Report => model.report.open = false,
            // The host's own to close.
            Layer::AreaNewMachine | Layer::AreaDialogs => {}
            Layer::Page if self.log_open => self.log_open = false,
            Layer::Page if model.settings.open => {
                model.settings.open = false;
                // The page under it, which scrolls in its place.
                self.page_turned();
            }
            Layer::Page => {}
        }
        self.model.more_menu_open = false;
        self.drop_menu();
    }

    /// A menu opened: its list starts at its top, or where the entry is that shows now.
    fn menu_opened(&self, kind: MenuKind) {
        self.menu_scroll.set_offset(Point::default());
        let entries = menu::entries(kind, &self.model, false);
        if let Some(at) = entries.iter().position(|entry| entry.current) {
            self.show_entry(&entries, at);
        }
    }

    /// Moves the open menu's list so that its entry `at` is in sight.
    fn show_entry(&self, entries: &[menu::Entry], at: usize) {
        let place = |at| menu::place(entries, at);
        show_child(&self.menu_scroll, place(at), place(entries.len() - 1) + 1);
    }

    /// Lets go of the window's own menu, if one is open.
    fn drop_menu(&mut self) {
        self.menu = None;
        self.menu_at = None;
        self.picker = None;
    }

    fn close_menu(&mut self) {
        self.drop_menu();
        if self.model.more_menu_open {
            self.model.more_menu_open = false;
            (self.on_action)(UiAction::CloseMoreMenu);
        }
    }

    /// Takes no clicks for a moment: the one meant for a question that just went away would land on what
    /// was under it, which can be the opposite of the answer (Click to Start under Force Stop).
    fn settle(&mut self, cx: &mut Context<Self>) {
        self.settling += 1;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLES_IN).await;
            let _ = this.update(cx, |view, cx| {
                view.settling -= 1;
                cx.notify();
            });
        })
        .detach();
    }

    fn emit_action(&mut self, action: UiAction, window: &mut Window, cx: &mut Context<Self>) {
        match &action {
            UiAction::ConfirmDialog | UiAction::CancelDialog => self.answered = true,
            #[cfg(not(target_os = "macos"))]
            UiAction::CloseWindow => window.remove_window(),
            // A token from this click, so that the screen comes forward as GTK's did.
            #[cfg(target_os = "linux")]
            UiAction::OpenScreen(_) => {
                if let Some(token) = self.activation.token(window, SCREEN_APP_ID) {
                    (self.on_action)(UiAction::ActivationToken(token));
                }
            }
            // The Windows app copies through its own controller.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            UiAction::CopyText(text) => self.copy_text(text.clone(), window, cx),
            UiAction::MinimizeWindow => window.minimize_window(),
            UiAction::MaximizeOrRestoreWindow => window.zoom_window(),
            UiAction::ToggleMachineBar => {
                self.model.machine_bar = !self.model.machine_bar;
                cx.notify();
            }
            UiAction::SelectMachine(key) => {
                self.model.selected_machine = Some(key.clone());
                self.leave_for(false, cx);
            }
            UiAction::SelectTab(tab) => {
                self.model.active_tab = *tab;
                self.leave_for(false, cx);
            }
            UiAction::ShowAllMachines(on) => self.leave_for(*on, cx),
            UiAction::SetTheme(t) => {
                self.model.theme = *t;
                cx.notify();
            }
            UiAction::SetAccent(a) => {
                self.model.accent = *a;
                cx.notify();
            }
            UiAction::SetBackdrop(b) => {
                self.model.backdrop = *b;
                self.last_backdrop = *b;
                let shown = self.shown(*b);
                window.set_background_appearance(crate::theme::window_background(shown));
                #[cfg(target_os = "macos")]
                if let Some(cb) = &self.on_backdrop {
                    cb(shown);
                }
                cx.notify();
            }
            // It would open under the question unseen, and take the keys once that is answered.
            UiAction::OpenPalette if self.model.dialog.is_some() => return,
            UiAction::OpenPalette => {
                self.close_menu();
                self.palette_scroll.set_offset(Point::default());
                self.model.palette.open = true;
                self.start_edit(TextFieldId::PaletteSearch, self.model.palette.query.clone());
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            // The host closes the open sheet, and Settings only when there is none over it.
            UiAction::CloseModal => {
                if self.log_open && !has_sheet(&self.model) {
                    // Only the window knows of it.
                    self.log_open = false;
                    cx.notify();
                    return;
                }
                self.answered |= self.model.dialog.is_some();
                self.close_top();
                self.end_edit();
                cx.notify();
            }
            // Enter and the Rename button both come here. The host returns the trimmed
            // name on success, or the original draft and an explanation on failure.
            _ if fields::submitted_name(self.active_field, &action) => self.dirty = false,
            _ => {}
        }
        (self.on_action)(action);
    }
}

/// The question open about the shown machine's storage.
fn shown_question(model: &AppModel) -> Option<&StorageAsk> {
    model.current_machine()?.areas.storage.asking.as_ref()
}

/// Moves a list so that its child `n` of `count` is in sight. At an end the list's own space shows too.
fn show_child(list: &ScrollHandle, n: usize, count: usize) {
    if n == 0 {
        list.set_offset(Point::default());
    } else if n + 1 == count {
        list.scroll_to_bottom();
    }
    list.scroll_to_item(n);
}

impl Focusable for GuesthouseView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
