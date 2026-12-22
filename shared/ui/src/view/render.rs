//! One frame of the window: the title bar, the page under it, and what lies over the page.

use super::GuesthouseView;
use super::reveal::Reveal;
use crate::areas::PageCx;
#[cfg(target_os = "linux")]
use crate::client_frame::framed;
use crate::components::DivWhenExt;
use crate::fields;
use crate::local::{Act, Room, TITLE_BAR};
use crate::machine_bar::render_machine_bar;
use crate::menu;
use crate::model::{MachineVm, UiAction};
use crate::text_input::{FieldFocus, TextFieldId};
use crate::theme::Palette;
use crate::titlebar::{Chrome, content_size, render_titlebar};
use crate::window_buttons::ButtonLayout;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// The page's space left and right.
const PAGE_SIDE: f32 = 24.0;

impl GuesthouseView {
    /// The colours of this frame. A custom colour that is half typed keeps its last good one.
    fn palette(&mut self, window: &Window) -> Palette {
        self.good_colors = self.model.custom_theme.or_last(&self.good_colors);
        Palette::build(
            self.model.theme,
            self.model.accent,
            self.shown(self.model.backdrop),
            &self.good_colors,
            window.appearance(),
        )
    }

    pub(super) fn is_dark(&mut self, window: &Window) -> bool {
        self.palette(window).is_dark
    }

    /// Brings the shown machine's item into the bar's sight when another shows, the bar comes, or the
    /// window's width changes. Between those the bar stays where it was scrolled to.
    fn scroll_bar(&mut self, room: Room) {
        let model = &self.model;
        let shown = model.current_machine().filter(|_| room.bar && !model.settings.open).map(MachineVm::key);
        let at = shown.and_then(|key| model.machines.iter().position(|m| m.key() == key));
        let at = at.map(|at| (at, room.width));
        if let Some((at, _)) = at.filter(|_| at != self.bar_at) {
            self.bar_scroll.scroll_to_item(at);
        }
        self.bar_at = at;
    }

    /// Whether the machine bar is over the page: on, with a machine to show, and not on All
    /// Machines, which lists them itself.
    fn bar_shows(&self) -> bool {
        self.model.machine_bar
            && !self.model.machines.is_empty()
            && !self.model.all_machines
            && self.model.service.lists_machines()
    }
}

impl Render for GuesthouseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette(window);
        let entity = cx.entity().clone();

        let emit = || {
            let entity = entity.clone();
            Box::new(move |action: UiAction, window: &mut Window, app: &mut gpui::App| {
                entity.update(app, |view, cx| view.emit_action(action, window, cx));
            }) as crate::areas::Emit
        };
        let perform = {
            let entity = entity.clone();
            Rc::new(move |acts: &[Act], window: &mut Window, app: &mut gpui::App| {
                entity.update(app, |view, cx| view.perform(acts, window, cx));
            })
        };
        let on_focus = {
            let entity = entity.clone();
            Arc::new(move |field: TextFieldId, window: &mut Window, app: &mut gpui::App| {
                entity.update(app, |view, cx| {
                    view.start_edit(field, fields::read(&view.model, field));
                    window.focus(&view.focus_handle, cx);
                    cx.notify();
                });
            })
        };
        let focus = FieldFocus {
            active: self.active_field,
            edit: self.active_field.map(|_| (self.edit.clone(), entity.clone())),
        };

        let (width, height) = content_size(window);
        let room = Room { width, height: height - TITLE_BAR, bar: self.bar_shows() };
        self.scroll_bar(room);
        let menu_drawn = Cell::new(false);
        let page_cx = PageCx {
            model: &self.model,
            p: &p,
            focus: &focus,
            on_focus,
            emit: &emit,
            perform,
            room,
            menu: self.open_menu(),
            menu_at: self.menu_at,
            picker: self.picker,
            menu_drawn: &menu_drawn,
            palette_scroll: &self.palette_scroll,
            menu_scroll: &self.menu_scroll,
            bar_scroll: &self.bar_scroll,
            reveal: Reveal {
                page: self.page_scroll.clone(),
                question: self.question.clone(),
                top: room.top(),
                foot: room.end() + self.under_note(),
            },
        };

        let no_buttons = ButtonLayout { left: Vec::new(), right: Vec::new() };
        // A floating window on Linux has round corners: what touches one rounds itself, as the
        // window's content mask is square.
        #[cfg(target_os = "linux")]
        let corner = crate::client_frame::corner_radius(window);
        #[cfg(not(target_os = "linux"))]
        let corner = px(0.0);
        let chrome = Chrome {
            buttons: self.buttons.as_ref().unwrap_or(&no_buttons),
            maximized: window.is_maximized(),
            corner,
        };

        let titlebar = render_titlebar(&page_cx, &chrome, window);
        let page = self.page(&page_cx);
        for image in &page.previews {
            self.previews.drawn(image);
        }
        let content = div()
            .id("main-scroll")
            .track_scroll(&self.page_scroll)
            .size_full()
            .bg(p.main_bg)
            .when(corner > px(0.0), |d| d.rounded_b(corner))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .px(px(PAGE_SIDE))
            .pt(px(room.top()))
            .pb(px(room.end() + self.under_note()))
            .flex()
            .flex_col()
            .gap(px(room.gap()))
            .child(page.content);

        // Keep the title bar outside `track_focus`, so that GPUI doesn't mark its clicks handled.
        let workspace = div()
            .id("workspace-area")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .relative()
            .child(content)
            .children(room.bar.then(|| render_machine_bar(&page_cx, window)))
            .children(self.staged(&page_cx))
            .children(self.sheet(corner, &page_cx))
            .children(self.toast(&page_cx));

        let root = div()
            .relative()
            .size_full()
            .font_family(crate::theme::ui_font_family())
            .text_size(px(13.5))
            .flex()
            .flex_col()
            .text_color(p.text)
            .child(titlebar)
            .child(workspace)
            .children(menu_drawn.get().then(|| menu::scrim(&page_cx)))
            .children((self.settling > 0).then(|| div().absolute().inset_0().top(px(TITLE_BAR)).occlude()));
        if !menu_drawn.get() {
            // Its button is not on the page any more: it would take keys and a click unseen, and open
            // by itself when the button is back.
            self.drop_menu();
        }
        #[cfg(target_os = "linux")]
        self.activation.prepare(window);
        framed(root, &p, window)
    }
}

/// On Windows and macOS the window's frame is the system's own.
#[cfg(not(target_os = "linux"))]
fn framed(root: gpui::Div, _p: &Palette, _window: &mut Window) -> gpui::Div {
    root
}
