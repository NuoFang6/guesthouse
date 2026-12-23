//! The window's view: what the last look at the guest found, graphics.conf as the Programs page has
//! it (the file's, with what was changed and not saved yet), the line along the bottom, and what
//! each control does. Looking, and asking root, run on GPUI's background threads: the desktop's
//! password window can stay open as long as someone likes.

use crate::conf::{Conf, Route, Rule, pattern_problem};
use crate::fex::{self, Home};
use crate::field::{Field, OnPress, field_box};
use crate::guest::{self, CONF, Seen};
use crate::monitor::page::Monitor;
use crate::performance::page::Performance;
use crate::root::{self, Ask};
use crate::window::{FirstPage, TITLE};
use crate::{pages, steam};
use gpui::{
    AppContext, ClipboardItem, Context, Div, Entity, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, SharedString, Stateful, Styled, Window, div, px,
};
use guesthouse_ui::line_edit::{EditMods, KeyEditOutcome, LineEdit};
use guesthouse_ui::setup::{self, OnClose, framed, linux_titlebar};
use guesthouse_ui::window_buttons::ButtonLayout;
use guesthouse_ui::{BackdropMode, Palette};
use std::rc::Rc;

/// The window's pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Status,
    Performance,
    Monitor,
    Programs,
    X86,
}

impl Tab {
    pub const ALL: [Tab; 5] = [Tab::Status, Tab::Performance, Tab::Monitor, Tab::Programs, Tab::X86];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Status => "Status",
            Tab::Performance => "Performance",
            Tab::Monitor => "Monitor",
            Tab::Programs => "Programs",
            Tab::X86 => "x86-64 programs",
        }
    }
}

/// The window's text fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The name in a program's line of graphics.conf, by its place in the list.
    Rule(usize),
    /// The name of a line to add.
    NewRule,
    /// The program to give FEX's Vulkan thunk.
    Thunk,
}

pub struct Panel {
    /// Frosted Glass where the desktop blurs behind windows, Solid where it doesn't, as the app's
    /// window is before anyone chose.
    backdrop: BackdropMode,
    /// The desktop's button layout, once it is known.
    pub buttons: Option<ButtonLayout>,
    focus: FocusHandle,
    pub tab: Tab,
    /// The Performance page, a view of its own.
    pub performance: Entity<Performance>,
    /// The Monitor page, a view of its own.
    pub monitor: Entity<Monitor>,
    pub seen: Seen,
    /// The file's own line for every program not named, which the Status page shows.
    pub file_default: Route,
    pub conf: Conf,
    /// The Programs page has changes the file doesn't: a look leaves them as they are.
    pub dirty: bool,
    pub new_rule: String,
    pub new_route: Route,
    /// The x86-64 page's Advanced part is open.
    pub advanced: bool,
    pub thunk_name: String,
    pub message: String,
    /// The administrator is being asked: nothing else that needs root starts meanwhile.
    pub busy: bool,
    /// The field with the caret, and its line as it is edited.
    active: Option<Input>,
    edit: LineEdit,
}

fn trimmed(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

impl Panel {
    /// The window's view, opening on the page asked for on the command line.
    pub fn new(seen: Seen, backdrop: BackdropMode, first: FirstPage, cx: &mut Context<Self>) -> Self {
        let conf = seen.conf();
        let performance = cx.new(|cx| Performance::new(backdrop, cx));
        cx.observe(&performance, |_, _, cx| cx.notify()).detach();
        let monitor = cx.new(|cx| Monitor::new(backdrop, cx));
        let tab = match first {
            FirstPage::Default => Tab::Status,
            FirstPage::Performance => Tab::Performance,
            FirstPage::Monitor => Tab::Monitor,
        };
        performance.update(cx, |perf, cx| perf.set_visible(tab == Tab::Performance, cx));
        monitor.update(cx, |monitor, cx| monitor.set_visible(tab == Tab::Monitor, cx));
        let mut panel = Self {
            backdrop,
            buttons: None,
            focus: cx.focus_handle(),
            tab,
            performance,
            monitor,
            file_default: conf.default.route,
            conf,
            seen,
            dirty: false,
            new_rule: String::new(),
            new_route: Route::Software,
            advanced: false,
            thunk_name: String::new(),
            message: String::new(),
            busy: false,
            active: None,
            edit: LineEdit::default(),
        };
        panel.load_conf(true);
        panel
    }

    fn say(&mut self, words: impl Into<String>, cx: &mut Context<Self>) {
        self.message = words.into();
        cx.notify();
    }

    pub fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.end_edit();
        self.performance.update(cx, |perf, cx| perf.set_visible(tab == Tab::Performance, cx));
        self.monitor.update(cx, |monitor, cx| monitor.set_visible(tab == Tab::Monitor, cx));
        cx.notify();
    }

    /// Looks at the guest again; what it finds replaces what the pages show.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.tab == Tab::Performance {
            if !self.performance.read(cx).can_refresh() {
                return;
            }
            self.performance.update(cx, |perf, cx| perf.refresh(cx));
        }
        if self.tab == Tab::Monitor {
            self.monitor.update(cx, |monitor, cx| monitor.look_at_driver(cx));
        }
        cx.spawn(async move |this, cx| {
            let seen = cx.background_executor().spawn(async { guest::look() }).await;
            let _ = this.update(cx, |panel, cx| {
                panel.seen = seen;
                panel.load_conf(false);
                cx.notify();
            });
        })
        .detach();
    }

    /// Stops any benchmark running on the Performance page before the window closes.
    pub fn stop_benchmark(&mut self, cx: &mut Context<Self>) {
        self.performance.update(cx, |perf, _| perf.stop_run_now());
    }

    /// The Programs page takes the file as it was last read, unless it has changes of its own.
    fn load_conf(&mut self, force: bool) {
        let conf = self.seen.conf();
        self.file_default = conf.default.route;
        if self.dirty && !force {
            return;
        }
        self.conf = conf;
        self.dirty = false;
        if matches!(self.active, Some(Input::Rule(_))) {
            self.end_edit();
        }
        if self.seen.conf.is_none() {
            self.message = format!("{CONF} is not there: pvg-mesa is not installed.");
        }
    }

    // The Programs page.

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.say("Not saved yet.", cx);
    }

    pub fn set_default(&mut self, route: Route, cx: &mut Context<Self>) {
        self.conf.default.route = route;
        self.changed(cx);
    }

    pub fn set_route(&mut self, index: usize, route: Route, cx: &mut Context<Self>) {
        if let Some(rule) = self.conf.rules.get_mut(index) {
            rule.route = route;
            self.changed(cx);
        }
    }

    pub fn remove_rule(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.conf.rules.len() {
            // The fields after it move up a place.
            if matches!(self.active, Some(Input::Rule(_))) {
                self.end_edit();
            }
            self.conf.rules.remove(index);
            self.changed(cx);
        }
    }

    pub fn set_new_route(&mut self, route: Route, cx: &mut Context<Self>) {
        self.new_route = route;
        cx.notify();
    }

    pub fn add_rule(&mut self, cx: &mut Context<Self>) {
        let key = trimmed(&self.new_rule).to_owned();
        if let Some(problem) = pattern_problem(&key) {
            self.say(problem, cx);
            return;
        }
        self.conf.rules.push(Rule { key, route: self.new_route, lead: Vec::new() });
        self.new_rule.clear();
        if self.active == Some(Input::NewRule) {
            self.edit = LineEdit::default();
        }
        self.changed(cx);
    }

    /// The file as it is, in place of what was changed here.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        self.load_conf(true);
        if self.seen.conf.is_some() {
            self.message.clear();
        }
        self.refresh(cx);
        cx.notify();
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        let mut conf = self.conf.clone();
        for rule in &mut conf.rules {
            let key = trimmed(&rule.key).to_owned();
            if let Some(problem) = pattern_problem(&key) {
                self.say(format!("Not saved: {problem}"), cx);
                return;
            }
            rule.key = key;
        }
        self.as_root(Ask::Graphics(conf.text()), cx);
    }

    // What needs root.

    /// Asks the root half, says how it went, and looks again.
    fn as_root(&mut self, what: Ask, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.say("Waiting for the administrator's permission…", cx);
        let saving = matches!(what, Ask::Graphics(_));
        cx.spawn(async move |this, cx| {
            let went = cx.background_executor().spawn(async move { root::ask(what) }).await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
                panel.message = match went {
                    Ok(()) if saving => {
                        panel.dirty = false;
                        format!("Saved to {CONF}. Programs started from now on follow it.")
                    }
                    Ok(()) => "Done.".to_owned(),
                    Err(why) => why,
                };
                panel.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    // The x86-64 page.

    /// FEX's system-wide rule; the switch then shows what Config.json says.
    pub fn set_rule(&mut self, on: bool, cx: &mut Context<Self>) {
        self.as_root(Ask::Fex(on), cx);
    }

    pub fn set_steam_quiet(&mut self, on: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let said = cx.background_executor().spawn(async move { steam::set(on) }).await;
            let _ = this.update(cx, |panel, cx| {
                panel.say(said, cx);
                panel.refresh(cx);
            });
        })
        .detach();
    }

    pub fn toggle_advanced(&mut self, cx: &mut Context<Self>) {
        self.advanced = !self.advanced;
        if self.active == Some(Input::Thunk) {
            self.end_edit();
        }
        cx.notify();
    }

    pub fn add_thunk(&mut self, cx: &mut Context<Self>) {
        let name = self.thunk_name.trim().to_owned();
        if !fex::program_name(&name) {
            self.say("A program's file name: letters, digits, . _ + -, as FEX knows it (e.g. cs2).", cx);
            return;
        }
        if let Err(why) = Home::of_account().add_thunk(&name) {
            self.say(why, cx);
            return;
        }
        self.thunk_name.clear();
        if self.active == Some(Input::Thunk) {
            self.edit = LineEdit::default();
        }
        self.say(format!("{name} uses FEX's Vulkan thunk from its next start."), cx);
        self.refresh(cx);
    }

    pub fn remove_thunk(&mut self, name: &str, cx: &mut Context<Self>) {
        if Home::of_account().remove_thunk(name) {
            self.say(format!("{name} draws through the x86-64 driver again from its next start."), cx);
        }
        self.refresh(cx);
    }

    // The text fields.

    fn value(&self, input: Input) -> &str {
        match input {
            Input::Rule(index) => self.conf.rules.get(index).map_or("", |rule| rule.key.as_str()),
            Input::NewRule => &self.new_rule,
            Input::Thunk => &self.thunk_name,
        }
    }

    /// A text field of the window, drawn with the caret when it has it.
    pub fn field(
        &self,
        input: Input,
        id: impl Into<SharedString>,
        placeholder: &str,
        enabled: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let panel = cx.entity().downgrade();
        let on_press: OnPress = Rc::new(move |at, extend, window, cx| {
            let _ = panel.update(cx, |panel, cx| panel.press(input, at, extend, window, cx));
        });
        let edit = (self.active == Some(input)).then_some(&self.edit);
        field_box(id, Field { value: self.value(input), placeholder, edit, enabled }, p, on_press)
    }

    /// A press in a field gives it the caret, where the press landed.
    fn press(&mut self, input: Input, at: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.active != Some(input) {
            self.active = Some(input);
            self.edit = LineEdit::new(self.value(input));
        }
        self.edit.move_to(at, extend);
        cx.notify();
    }

    fn end_edit(&mut self) {
        self.active = None;
        self.edit = LineEdit::default();
    }

    /// The line changed: its field's value follows, and a program's new name is a change to save.
    fn commit(&mut self, cx: &mut Context<Self>) {
        let text = self.edit.text.clone();
        match self.active {
            Some(Input::Rule(index)) => {
                if let Some(rule) = self.conf.rules.get_mut(index) {
                    rule.key = text;
                    self.changed(cx);
                }
            }
            Some(Input::NewRule) => self.new_rule = text,
            Some(Input::Thunk) => self.thunk_name = text,
            None => {}
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.active else { return };
        let keystroke = &event.keystroke;
        let m = keystroke.modifiers;
        let mods = EditMods { ctrl: m.control, shift: m.shift, alt: m.alt };
        match self.edit.key(&keystroke.key, mods) {
            // Not an editing key: a printable one's text goes into the line.
            KeyEditOutcome::Ignored => match keystroke.key_char.as_deref() {
                Some(text) if !(m.control || m.alt || m.platform || m.function) => {
                    self.edit.insert(text);
                    self.commit(cx);
                }
                _ => return,
            },
            KeyEditOutcome::Changed => self.commit(cx),
            KeyEditOutcome::Moved => cx.notify(),
            KeyEditOutcome::Copy(text) => {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            KeyEditOutcome::Cut(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.commit(cx);
            }
            KeyEditOutcome::Paste => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.edit.insert(&text);
                    self.commit(cx);
                }
            }
            KeyEditOutcome::Submit => match input {
                Input::NewRule => self.add_rule(cx),
                Input::Thunk => self.add_thunk(cx),
                Input::Rule(_) => {}
            },
            KeyEditOutcome::Escape => {
                self.end_edit();
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_benchmark(cx);
        window.remove_window();
        cx.quit();
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The desktop's light or dark, in the app's own colours.
        let p = crate::window::palette(self.backdrop, window);
        let mut parts = Vec::new();
        let mut footer = Vec::new();
        pages::build(self, &p, &mut parts, &mut footer, cx);
        // The page's parts in one column that has the keys: each part keeps its height and the
        // column scrolls, as a flex column would squeeze the cards. The titlebar stays outside it.
        let column = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .children(parts.into_iter().map(|part| div().flex_shrink_0().child(part)));
        let panel = cx.entity().downgrade();
        let on_close: OnClose = Rc::new(move |window, cx| {
            let _ = panel.update(cx, |panel, cx| panel.close(window, cx));
        });
        // No buttons until the desktop's layout is known, so they don't jump from one side to the other.
        let layout = self.buttons.clone().unwrap_or(ButtonLayout { left: Vec::new(), right: Vec::new() });
        let titlebar = linux_titlebar(TITLE, &p, &layout, window.is_maximized(), on_close);
        let header = div().flex_shrink_0().child(titlebar).child(pages::tabs(self, &p, cx));
        let page = div().size_full().child(setup::page(header, vec![column.into_any_element()], footer, &p));
        framed(page, &p, window)
    }
}
