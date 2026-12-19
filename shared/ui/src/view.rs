//! Root GPUI view uniting titlebar, sidebar, machine tabs, service banners, and modals.

use crate::areas::{self, PageCx};
#[cfg(target_os = "linux")]
use crate::client_frame::framed;
use crate::components::{BtnKind, DivWhenExt, card, clickable_btn, notice_banner};
use crate::dock::render_dock;
use crate::fields;
use crate::fleet::render_fleet;
use crate::install_view::render_install_view;
use crate::line_edit::{EditMods, KeyEditOutcome, LineEdit};
use crate::modals::{render_confirm_dialog, render_more_menu, render_palette_modal, render_settings_modal};
use crate::model::{AppModel, PathRequest, ServiceView, TabId, UiAction};
use crate::new_machine_modal::render_new_machine_modal;
use crate::overview::{drawn_preview, render_overview};
use crate::overview_stage::render_subtab_header;
use crate::power_menu::render_power_popover;
use crate::preview_release::{self, DrawnPreviews};
use crate::report_modal::render_report_modal;
use crate::tabs::{render_hardware, render_network, render_sharing, render_storage};
use crate::text_field::FieldLayout;
use crate::text_input::{FieldFocus, TextFieldId};
use crate::theme::{BackdropMode, Palette};
use crate::titlebar::{Chrome, actions_right_inset, render_titlebar};
use crate::window_buttons::ButtonLayout;
use gpui::{
    ClipboardItem, Context, Div, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Window, div, px,
};
use std::sync::Arc;

/// The window a chooser opens over, where the platform's chooser can be told.
#[cfg(target_os = "linux")]
type Parent = crate::file_chooser::Parent;
#[cfg(not(target_os = "linux"))]
type Parent = ();

#[cfg(target_os = "linux")]
fn parent_of(window: &Window) -> Option<Parent> {
    Parent::of(window)
}

#[cfg(not(target_os = "linux"))]
fn parent_of(_window: &Window) -> Option<Parent> {
    None
}

/// Main root entity rendered inside the GPUI window.
/// The application id of the Linux screens' windows, which a token names.
#[cfg(target_os = "linux")]
const SCREEN_APP_ID: &str = "io.github.xnixy.Guesthouse.Screen";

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
    /// chosen either way (a desktop can blur without saying so); without it the Settings sheet says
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
    /// The screen previews drawn, let go of in GPUI when the host replaces them (`preview_release.rs`).
    previews: DrawnPreviews,
    /// Showing the All Machines live Fleet Wall instead of a single machine stage.
    fleet_open: bool,
    /// Showing the split power popover (Shut Down, Restart, Force Restart, Force Off).
    power_menu_open: bool,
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
            previews: DrawnPreviews::default(),
            fleet_open: false,
            power_menu_open: false,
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

        // The host can also change the selection, for example when it removes a machine.
        if self.active_field.is_some_and(|field| !fields::still_shown(&self.model, &next, field)) {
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

        if next.palette.open && !self.model.palette.open {
            self.start_edit(TextFieldId::PaletteSearch, next.palette.query.clone());
        } else if next.new_machine.open && !self.model.new_machine.open {
            self.start_edit(TextFieldId::NewMachineName, next.new_machine.name.clone());
        } else if !next.palette.open
            && !next.new_machine.open
            && !next.report.open
            && matches!(
                self.active_field,
                Some(
                    TextFieldId::PaletteSearch
                        | TextFieldId::NewMachineName
                        | TextFieldId::NewMachineInstaller
                        | TextFieldId::NewMachineUser
                        | TextFieldId::NewMachineLocation
                        | TextFieldId::NewMachineShareFolder
                        | TextFieldId::ReportNote
                        | TextFieldId::ReportContact
                        | TextFieldId::CustomBgColor
                        | TextFieldId::CustomSurfaceColor
                        | TextFieldId::CustomTextColor
                        | TextFieldId::CustomAccentColor
                )
            )
        {
            self.end_edit();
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

    /// Opens the desktop's chooser for `request` over `parent`, and tells the host what was chosen. On
    /// Linux that is the FileChooser portal asked with the request's title and filters, and GPUI's
    /// prompt when no portal answers; elsewhere GPUI's prompt, which has neither.
    fn choose_paths(&mut self, request: PathRequest, parent: Option<Parent>, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        cx.spawn(async move |this, cx| {
            let id = request.id;
            match crate::file_chooser::ask(parent, request.clone()).await {
                crate::file_chooser::Answer::Chosen(paths) => {
                    let _ = this.update(cx, |view, _| (view.on_action)(UiAction::PathsChosen { id, paths }));
                }
                // GPUI's own prompt asks the same portal: the user is told what is missing instead.
                crate::file_chooser::Answer::Failed(why) => {
                    let _ = this.update(cx, |view, _| (view.on_action)(UiAction::PathsFailed { id, why }));
                }
            }
        })
        .detach();
        #[cfg(not(target_os = "linux"))]
        {
            let _ = parent;
            self.prompt_for_paths(request, cx);
        }
    }

    /// GPUI's own chooser for `request`, and the host told what was chosen: Windows' dialogs.
    #[cfg(not(target_os = "linux"))]
    fn prompt_for_paths(&mut self, request: PathRequest, cx: &mut Context<Self>) {
        use crate::model::PathKind;
        use gpui::{AsyncApp, PathPromptOptions, SharedString, WeakEntity};
        use std::path::PathBuf;
        let id = request.id;
        let answer = move |this: WeakEntity<Self>, cx: &mut AsyncApp, paths: Vec<PathBuf>| {
            let _ = this.update(cx, |view, _| (view.on_action)(UiAction::PathsChosen { id, paths }));
        };
        match request.kind {
            PathKind::Open { folders, multiple, accept } => {
                let chosen = cx.prompt_for_paths(PathPromptOptions {
                    files: !folders,
                    directories: folders,
                    multiple,
                    prompt: accept.map(SharedString::from),
                });
                cx.spawn(async move |this, cx| {
                    let paths = chosen.await.ok().and_then(Result::ok).flatten().unwrap_or_default();
                    answer(this, cx, paths);
                })
                .detach();
            }
            PathKind::Save { folder, name } => {
                let chosen = cx.prompt_for_new_path(&folder, name.as_deref());
                cx.spawn(async move |this, cx| {
                    let path = chosen.await.ok().and_then(Result::ok).flatten();
                    answer(this, cx, path.into_iter().collect());
                })
                .detach();
            }
        }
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

    fn emit_action(&mut self, action: UiAction, window: &mut Window, cx: &mut Context<Self>) {
        match &action {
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
            UiAction::ToggleSidebar => {
                self.model.sidebar_open = !self.model.sidebar_open;
                cx.notify();
            }
            UiAction::SelectMachine(key) => {
                self.end_edit();
                self.model.selected_machine = Some(key.clone());
                self.model.more_menu_open = false;
                self.fleet_open = false;
                self.power_menu_open = false;
                cx.notify();
            }
            UiAction::SelectTab(tab) => {
                self.model.active_tab = *tab;
                self.model.more_menu_open = false;
                self.fleet_open = false;
                self.power_menu_open = false;
                cx.notify();
            }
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
            UiAction::OpenPalette => {
                self.model.palette.open = true;
                self.start_edit(TextFieldId::PaletteSearch, self.model.palette.query.clone());
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            UiAction::CloseModal => {
                self.model.palette.open = false;
                self.model.new_machine.open = false;
                self.model.settings.open = false;
                self.model.report.open = false;
                self.model.dialog = None;
                self.model.more_menu_open = false;
                self.power_menu_open = false;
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

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let m = &event.keystroke.modifiers;
        let primary = if cfg!(target_os = "macos") { m.platform } else { m.control };
        let mods = EditMods { ctrl: primary, shift: m.shift, alt: m.alt };

        // Ctrl+K (or Cmd+K on macOS) opens the palette, and closes it again.
        if mods.ctrl && !mods.alt && key == "k" {
            let action = if self.model.palette.open { UiAction::CloseModal } else { UiAction::OpenPalette };
            self.emit_action(action, window, cx);
            cx.stop_propagation();
            return;
        }

        // The host's own keys, where it has them (the Linux app's Ctrl+N, Ctrl+comma, Ctrl+Q, Ctrl+?).
        if let Some(action) = areas::dialogs::key(&self.model, key, mods.ctrl, mods.alt) {
            self.emit_action(action, window, cx);
            cx.stop_propagation();
            return;
        }

        if self.model.palette.open && matches!(key, "up" | "down" | "enter") {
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

impl Focusable for GuesthouseView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GuesthouseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let os_appearance = window.appearance();
        let p = Palette::build(
            self.model.theme,
            self.model.accent,
            self.shown(self.model.backdrop),
            &self.model.custom_theme,
            os_appearance,
        );
        let entity = cx.entity().clone();
        let entity_focus = entity.clone();

        let emit_factory = || {
            let ent = entity.clone();
            Box::new(move |action: UiAction, win: &mut Window, app: &mut gpui::App| {
                ent.update(app, |view, view_cx| view.emit_action(action, win, view_cx));
            }) as Box<dyn Fn(UiAction, &mut Window, &mut gpui::App)>
        };

        let focus = FieldFocus {
            active: self.active_field,
            edit: self.active_field.map(|_| (self.edit.clone(), entity.clone())),
        };
        let on_focus_field = Arc::new({
            let ent = entity_focus.clone();
            move |field: TextFieldId, win: &mut Window, app: &mut gpui::App| {
                ent.update(app, |view, view_cx| {
                    view.start_edit(field, fields::read(&view.model, field));
                    win.focus(&view.focus_handle, view_cx);
                    view_cx.notify();
                });
            }
        });
        let focus_cb = {
            let f = Arc::clone(&on_focus_field);
            move |field: TextFieldId, win: &mut Window, app: &mut gpui::App| f(field, win, app)
        };

        // What the areas draw with (`areas/`).
        let page_cx = PageCx {
            model: &self.model,
            p: &p,
            focus: &focus,
            on_focus: on_focus_field.clone(),
            emit: &emit_factory,
        };

        let no_buttons = ButtonLayout { left: Vec::new(), right: Vec::new() };
        // A floating window on Linux has round corners: what touches one rounds itself, as the
        // window's content mask is square.
        #[cfg(target_os = "linux")]
        let r = crate::client_frame::corner_radius(window);
        #[cfg(not(target_os = "linux"))]
        let r = px(0.);
        let chrome = Chrome {
            buttons: self.buttons.as_ref().unwrap_or(&no_buttons),
            maximized: window.is_maximized(),
            corner: r,
            width: crate::titlebar::content_width(window),
        };
        let ent_fleet_tb = entity.clone();
        let ent_fleet_dock = entity.clone();
        let ent_select_dock = entity.clone();
        let ent_select_fleet = entity.clone();
        let ent_tab = entity.clone();
        let ent_power_ov = entity.clone();
        let ent_power_sub = entity.clone();
        let ent_power_close = entity.clone();
        let ent_power_pick = entity.clone();

        let titlebar = render_titlebar(
            &self.model,
            self.fleet_open,
            &p,
            &chrome,
            move |_, _, app| {
                ent_fleet_tb.update(app, |view, view_cx| {
                    view.fleet_open = !view.fleet_open;
                    view.power_menu_open = false;
                    view_cx.notify();
                });
            },
            move |tab, win, app| {
                ent_tab.update(app, |view, view_cx| view.emit_action(UiAction::SelectTab(tab), win, view_cx));
            },
            emit_factory,
        );

        let mut content = div()
            .id("main-scroll")
            .track_scroll(&self.page_scroll)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .bg(p.main_bg)
            .overflow_y_scroll()
            .overflow_x_hidden()
            .px(px(24.0))
            .py(px(20.0))
            .flex()
            .flex_col()
            .gap(px(16.0));

        if let Some(news) = &self.model.news {
            let e_news = emit_factory();
            let e_update = emit_factory();
            let update = self.model.news_button.as_ref().map(|label| {
                clickable_btn("news-update", label, BtnKind::Primary, true, &p, move |_, w, cx| {
                    e_update(UiAction::ApplyUpdate, w, cx)
                })
            });
            let dismiss = (!self.model.news_busy).then(|| {
                clickable_btn("news-dismiss", "Dismiss", BtnKind::Secondary, true, &p, move |_, w, cx| {
                    e_news(UiAction::DismissNews, w, cx)
                })
            });
            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .rounded(px(10.0))
                    .bg(p.accent_bg)
                    .border_1()
                    .border_color(p.accent)
                    .px(px(14.0))
                    .py(px(10.0))
                    // A long line, such as why an update failed, wraps beside the buttons.
                    .child(
                        div().flex_1().min_w_0().text_size(px(12.5)).text_color(p.text).child(news.clone()),
                    )
                    .child(div().flex_shrink_0().flex().gap(px(8.0)).children(update).children(dismiss)),
            );
        }

        let mut shown_preview = None;
        content = match &self.model.service {
            ServiceView::Connecting => content.child(card(&p).child(
                div().text_size(px(13.5)).text_color(p.subtext).child(self.model.host.connecting.clone()),
            )),
            ServiceView::NeedsOwner { note, action_label, busy } => {
                let e_owner = emit_factory();
                content.child(card(&p).child(notice_banner(note, false, &p)).child(clickable_btn(
                    "svc-owner-btn",
                    action_label,
                    BtnKind::Primary,
                    !*busy,
                    &p,
                    move |_, w, cx| e_owner(UiAction::RunAssignOwner, w, cx),
                )))
            }
            ServiceView::ServiceAway { reason, retry_label } => {
                let e_retry = emit_factory();
                content.child(card(&p).child(notice_banner(reason, true, &p)).child(clickable_btn(
                    "svc-retry-btn",
                    retry_label,
                    BtnKind::Primary,
                    true,
                    &p,
                    move |_, w, cx| e_retry(UiAction::RetryService, w, cx),
                )))
            }
            ServiceView::Ready => {
                if self.fleet_open && !self.model.machines.is_empty() {
                    for m in &self.model.machines {
                        if let Some(img) = drawn_preview(m) {
                            self.previews.drawn(img);
                        }
                    }
                    content.child(render_fleet(
                        &self.model,
                        &p,
                        move |key, win, app| {
                            ent_select_fleet.update(app, |view, view_cx| {
                                view.fleet_open = false;
                                view.emit_action(UiAction::SelectMachine(key), win, view_cx);
                            });
                        },
                        emit_factory,
                    ))
                } else if let Some(m) = self.model.current_machine() {
                    if let Some(install) = &m.install_view {
                        content.child(render_install_view(m, install, &p, emit_factory))
                    } else {
                        let tab = self.model.shown_tab();
                        let areas_only = self.model.areas_only && tab != TabId::Overview;
                        let power_open = self.power_menu_open;
                        let tab_el = match tab {
                            _ if areas_only => page_column(),
                            TabId::Overview => {
                                shown_preview = drawn_preview(m).cloned();
                                render_overview(
                                    &self.model,
                                    m,
                                    &p,
                                    power_open,
                                    move |_, _, app| {
                                        ent_power_ov.update(app, |view, view_cx| {
                                            view.power_menu_open = !view.power_menu_open;
                                            view.model.more_menu_open = false;
                                            view_cx.notify();
                                        });
                                    },
                                    emit_factory,
                                )
                            }
                            TabId::Sharing => render_sharing(&self.model.host, m, &p, emit_factory),
                            TabId::Hardware => render_hardware(m, &p, emit_factory),
                            TabId::Network => {
                                render_network(&self.model, m, &focus, &p, focus_cb.clone(), emit_factory)
                            }
                            TabId::Storage => render_storage(m, &focus, &p, focus_cb.clone(), emit_factory),
                            // Pages only other hosts have: what is on them comes from the areas.
                            TabId::Display
                            | TabId::Devices
                            | TabId::Apps
                            | TabId::Plugins
                            | TabId::Advanced => page_column(),
                        };
                        let sections = areas::machine_sections(tab, m, &page_cx);
                        let own_page = !areas_only && TabId::ALL.contains(&tab);
                        let subtab_hdr = (tab != TabId::Overview).then(|| {
                            render_subtab_header(
                                m,
                                &p,
                                power_open,
                                move |_, _, app| {
                                    ent_power_sub.update(app, |view, view_cx| {
                                        view.power_menu_open = !view.power_menu_open;
                                        view.model.more_menu_open = false;
                                        view_cx.notify();
                                    });
                                },
                                emit_factory,
                            )
                        });
                        if sections.is_empty() && !own_page {
                            content.children(subtab_hdr).child(tab_el.child(empty_page(&p)))
                        } else {
                            content.children(subtab_hdr).child(tab_el.children(sections))
                        }
                    }
                } else {
                    let e_new = emit_factory();
                    content.child(
                        card(&p)
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text)
                                    .child("Welcome to Guesthouse"),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(p.subtext)
                                    .child("Create a virtual machine to get started."),
                            )
                            .child(clickable_btn(
                                "empty-new-vm",
                                "+ New Machine",
                                BtnKind::Primary,
                                true,
                                &p,
                                move |_, w, cx| e_new(UiAction::OpenNewMachine, w, cx),
                            )),
                    )
                }
            }
        };

        if let Some(image) = &shown_preview {
            self.previews.drawn(image);
        }

        let modal_node: Option<Div> = if let Some(dlg) = &self.model.dialog {
            Some(render_confirm_dialog(dlg, &p, emit_factory))
        } else if self.model.palette.open {
            Some(render_palette_modal(&self.model.palette, &focus, &p, focus_cb.clone(), emit_factory))
        } else if self.model.new_machine.open {
            Some(render_new_machine_modal(
                &self.model.host,
                &self.model.new_machine,
                &focus,
                &p,
                focus_cb.clone(),
                emit_factory,
            ))
        } else if self.model.settings.open {
            Some(render_settings_modal(&self.model, &self.model.settings, &focus, &p, focus_cb, emit_factory))
        } else if self.model.report.open {
            Some(render_report_modal(&self.model.report, &focus, &p, focus_cb, emit_factory))
        } else {
            areas::modal(&self.model, &page_cx)
        };

        let body = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(content.when(r > px(0.) && !self.model.sidebar_open, |c| c.rounded_b(r)))
            .when(self.model.sidebar_open, |d| {
                d.child(
                    render_dock(
                        &self.model,
                        self.fleet_open,
                        &p,
                        move |key, win, app| {
                            ent_select_dock.update(app, |view, view_cx| {
                                view.fleet_open = false;
                                view.emit_action(UiAction::SelectMachine(key), win, view_cx);
                            });
                        },
                        move |_, _, app| {
                            ent_fleet_dock.update(app, |view, view_cx| {
                                view.fleet_open = !view.fleet_open;
                                view.power_menu_open = false;
                                view_cx.notify();
                            });
                        },
                        emit_factory,
                    )
                    .when(r > px(0.), |s| s.rounded_b(r)),
                )
            });

        // Keep `titlebar` outside `track_focus` so GPUI does not mark titlebar clicks handled.
        let mut workspace = div()
            .id("workspace-area")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .relative()
            .flex()
            .child(body);

        if self.model.more_menu_open {
            let e_bg = emit_factory();
            workspace = workspace.child(
                div()
                    .id("more-scrim")
                    .absolute()
                    .inset_0()
                    // Nothing behind an open menu or sheet takes the mouse, the wheel included: the
                    // page under it doesn't scroll.
                    .occlude()
                    .on_click(move |_, w, cx| e_bg(UiAction::CloseMoreMenu, w, cx))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .justify_end()
                            .pr(actions_right_inset(&chrome) + px(2.0))
                            .pt(px(6.0))
                            .child(render_more_menu(&self.model, &p, emit_factory)),
                    ),
            );
        }

        if self.power_menu_open
            && let Some(m) = self.model.current_machine()
            && !m.power_menu.is_empty()
        {
            workspace = workspace.child(
                div()
                    .id("power-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_click(move |_, _, app| {
                        ent_power_close.update(app, |view, view_cx| {
                            view.power_menu_open = false;
                            view_cx.notify();
                        });
                    })
                    .child(div().w_full().flex().justify_end().pr(px(24.0)).pt(px(74.0)).child(
                        render_power_popover(m, &p, move |action, win, app| {
                            ent_power_pick.update(app, |view, view_cx| {
                                view.power_menu_open = false;
                                view.emit_action(action, win, view_cx);
                            });
                        }),
                    )),
            );
        }

        if let Some(sheet) = modal_node {
            let e_scrim = emit_factory();
            workspace = workspace.child(
                div()
                    .id("modal-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .when(r > px(0.), |s| s.rounded_b(r))
                    .bg(p.modal_scrim)
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_click(move |_, w, cx| e_scrim(UiAction::CloseModal, w, cx))
                    .child(sheet),
            );
        }

        if let Some(toast) = &self.model.toast {
            let e_toast = emit_factory();
            workspace = workspace.child(
                div()
                    .id("toast-banner")
                    .absolute()
                    .bottom(px(18.0))
                    .right(px(18.0))
                    .max_w(px(420.0))
                    .rounded(px(10.0))
                    .bg(p.modal_bg)
                    .shadow_lg()
                    .border_1()
                    .border_color(if toast.is_error { p.red } else { p.border_strong })
                    .px(px(14.0))
                    .py(px(10.0))
                    .text_size(px(12.5))
                    .text_color(if toast.is_error { p.red } else { p.text })
                    .on_click(move |_, w, cx| e_toast(UiAction::DismissToast, w, cx))
                    .child(toast.message.clone()),
            );
        }

        let root = div()
            .size_full()
            .font_family(crate::theme::ui_font_family())
            .flex()
            .flex_col()
            .text_color(p.text)
            .child(titlebar)
            .child(workspace);
        #[cfg(target_os = "linux")]
        self.activation.prepare(window);
        framed(root, &p, window)
    }
}

/// A machine's page: its cards in a column.
fn page_column() -> Div {
    div().w_full().min_w_0().flex().flex_col().gap(px(12.0))
}

/// A tab with no card for this machine, as Apps for a machine that isn't Windows.
fn empty_page(p: &Palette) -> Div {
    card(p)
        .child(div().text_size(px(13.0)).text_color(p.subtext).child("Nothing to set here for this machine."))
}

/// On Windows and macOS the window's frame is the OS's own, through the titlebar's `WindowControlArea`s.
#[cfg(not(target_os = "linux"))]
fn framed(root: Div, _p: &Palette, _window: &mut Window) -> Div {
    root
}
