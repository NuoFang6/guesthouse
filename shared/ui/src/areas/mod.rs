//! The areas the Linux app's pages are built in, each owned by one person at a time: a model file
//! (`AREA.rs`: what it shows, its actions, its text fields) and a view file (`AREA_view.rs`). This
//! file registers each area once, in each place the window asks the areas for something; adding to
//! an area does not touch it. `shared/ui/README.md` says how to add a page.

pub mod devices;
pub mod devices_view;
pub mod dialogs;
pub mod dialogs_view;
pub mod display;
pub mod display_view;
pub mod network;
pub mod network_view;
pub mod new_machine;
pub mod new_machine_view;
pub mod placement;
pub(crate) mod rows;
pub mod storage;
pub mod storage_view;

use crate::color_picker::Picker;
use crate::components::{masked_field_box, segmented};
use crate::local::{Act, Local, MenuKind, Room};
use crate::model::{AppModel, MachineVm, TabId, UiAction};
use crate::text_input::{FieldFocus, TextFieldId};
use crate::theme::Palette;
use crate::view::reveal::Reveal;
use gpui::{AnyElement, App, ClickEvent, Div, ScrollHandle, SharedString, Stateful, Window};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// What the machine-level areas show for one machine, in `MachineVm::areas`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MachineAreas {
    pub display: display::DisplayArea,
    pub storage: storage::StorageArea,
    pub network: network::NetworkArea,
    pub devices: devices::DevicesArea,
}

/// What the app-level areas show, in `AppModel::areas`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppAreas {
    pub new_machine: new_machine::NewMachineArea,
    pub dialogs: dialogs::DialogsArea,
}

/// How a click reaches the window's handler.
pub(crate) type Emit = Box<dyn Fn(UiAction, &mut Window, &mut App)>;
/// A reference-counted emitter for virtualized list item closures on the UI thread.
pub(crate) type SharedEmit = Rc<dyn Fn(UiAction, &mut Window, &mut App)>;
/// What focusing a text field does.
pub(crate) type OnFocus = Arc<dyn Fn(TextFieldId, &mut Window, &mut App)>;
/// How a click reaches the window with what it does, some of it the window's own.
pub(crate) type Perform = Rc<dyn Fn(&[Act], &mut Window, &mut App)>;

/// What an area's view draws with: the whole model, the colours, and the window's handlers.
pub struct PageCx<'a> {
    pub model: &'a AppModel,
    pub p: &'a Palette,
    pub(crate) focus: &'a FieldFocus,
    pub(crate) on_focus: OnFocus,
    pub(crate) emit: &'a dyn Fn() -> Emit,
    pub(crate) perform: Perform,
    pub(crate) room: Room,
    /// The menu that is open, and the entry the arrow keys are on.
    pub(crate) menu: Option<MenuKind>,
    pub(crate) menu_at: Option<usize>,
    /// The custom colour being picked, while its menu is open.
    pub(crate) picker: Option<Picker>,
    /// Set as the open menu is drawn: its button may have gone from the page.
    pub(crate) menu_drawn: &'a Cell<bool>,
    /// Where the lists of the palette, the open menu and the machine bar are scrolled to.
    pub(crate) palette_scroll: &'a ScrollHandle,
    pub(crate) menu_scroll: &'a ScrollHandle,
    pub(crate) bar_scroll: &'a ScrollHandle,
    /// Brings a question that has just opened into sight.
    pub(crate) reveal: Reveal,
}

impl PageCx<'_> {
    /// A click handler that sends `action` to the host.
    pub fn on(&self, action: UiAction) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let emit = (self.emit)();
        move |_, window, cx| emit(action.clone(), window, cx)
    }

    /// A click handler that does `acts`, in their order.
    pub(crate) fn act(&self, acts: Vec<Act>) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let perform = Rc::clone(&self.perform);
        move |_, window, cx| perform(&acts, window, cx)
    }

    /// A click handler that changes the window's own state.
    pub(crate) fn go(&self, change: Local) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        self.act(vec![Act::Window(change)])
    }

    /// A shared action emitter for virtualized list item closures, which outlive `PageCx`.
    pub(crate) fn emitter(&self) -> SharedEmit {
        let emit = (self.emit)();
        Rc::new(move |action, window, cx| emit(action, window, cx))
    }

    /// One choice of `labels`, the `chosen` one marked; a click on another sends `action(its index)`
    /// when `can_edit`.
    pub fn choices(
        &self,
        id: &str,
        labels: &[String],
        chosen: usize,
        can_edit: bool,
        action: impl Fn(usize) -> UiAction,
    ) -> Div {
        segmented(id, labels, Some(chosen), can_edit, self.p, |n| self.on(action(n)))
    }

    /// A one-line text field showing `value`, typed into through the window's input handler.
    pub fn text_field(
        &self,
        id: impl Into<SharedString>,
        field: TextFieldId,
        value: &str,
        placeholder: &str,
    ) -> Stateful<Div> {
        let on_focus = self.on_focus.clone();
        let masked = is_masked(self.model, field);
        masked_field_box(
            id,
            field,
            value,
            placeholder,
            masked,
            self.focus,
            self.p,
            move |field, window, cx| on_focus(field, window, cx),
        )
    }
}

/// The cards of a tab, each at its place in `placement::PLACEMENT`: lower comes first, and the
/// several cards of one place keep their order. Areas add theirs with `Cards::put`.
#[derive(Default)]
pub struct Cards(Vec<(u32, AnyElement)>);

impl Cards {
    fn push(&mut self, place: u32, card: AnyElement) {
        self.0.push((place, card));
    }
}

/// The cards the areas put on `tab` of machine `m`, in the table's order (`placement.rs`).
pub(crate) fn machine_sections(tab: TabId, m: &MachineVm, cx: &PageCx) -> Vec<AnyElement> {
    let mut cards = Cards::default();
    display_view::sections(tab, &m.areas.display, cx, &mut cards);
    storage_view::sections(tab, &m.areas.storage, cx, &mut cards);
    network_view::sections(tab, &m.areas.network, cx, &mut cards);
    devices_view::sections(tab, &m.areas.devices, cx, &mut cards);
    // A stable sort: the same place keeps the order the areas pushed in.
    cards.0.sort_by_key(|(place, _)| *place);
    cards.0.into_iter().map(|(_, card)| card).collect()
}

/// The first app-level area's modal that is open, if any.
pub(crate) fn modal(model: &AppModel, cx: &PageCx) -> Option<Div> {
    new_machine_view::modal(&model.areas.new_machine, cx)
        .or_else(|| dialogs_view::modal(&model.areas.dialogs, cx))
}

/// Whether a field holds a secret: it is never copied out, and never written in a log.
pub fn is_secret(field: TextFieldId) -> bool {
    matches!(field, TextFieldId::NewMachine(f) if new_machine::is_secret(f))
}

/// Whether a secret field shows dots now, which its area's show control can change.
pub(crate) fn is_masked(model: &AppModel, field: TextFieldId) -> bool {
    match field {
        TextFieldId::NewMachine(f) => new_machine::is_masked(model, f),
        _ => false,
    }
}

/// The value an area's text field shows. `None` for the window's own fields.
pub(crate) fn read_field(model: &AppModel, field: TextFieldId) -> Option<String> {
    Some(match field {
        TextFieldId::Display(f) => display::read_field(model, f),
        TextFieldId::Storage(f) => storage::read_field(model, f),
        TextFieldId::Network(f) => network::read_field(model, f),
        TextFieldId::Devices(f) => devices::read_field(model, f),
        TextFieldId::NewMachine(f) => new_machine::read_field(model, f),
        TextFieldId::Dialogs(f) => dialogs::read_field(model, f),
        _ => return None,
    })
}

/// Keeps what was typed in an area's text field. False for the window's own fields.
pub(crate) fn write_field(model: &mut AppModel, field: TextFieldId, value: String) -> bool {
    match field {
        TextFieldId::Display(f) => display::write_field(model, f, value),
        TextFieldId::Storage(f) => storage::write_field(model, f, value),
        TextFieldId::Network(f) => network::write_field(model, f, value),
        TextFieldId::Devices(f) => devices::write_field(model, f, value),
        TextFieldId::NewMachine(f) => new_machine::write_field(model, f, value),
        TextFieldId::Dialogs(f) => dialogs::write_field(model, f, value),
        _ => return false,
    }
    true
}

/// Whether an area still shows its text field `field`. One it took away, as a question it answered,
/// loses the caret, and what was typed in it goes, so it never shows in the next field of that id.
/// Every field that is not an area's, and an area's that has not said, is shown.
pub(crate) fn shows_field(model: &AppModel, field: TextFieldId) -> bool {
    match field {
        TextFieldId::Storage(f) => storage::shows_field(model, f),
        _ => true,
    }
}

/// What Enter in an area's text field asks for.
pub(crate) fn submit(field: TextFieldId) -> Option<UiAction> {
    match field {
        TextFieldId::Display(f) => display::submit(f),
        TextFieldId::Storage(f) => storage::submit(f),
        TextFieldId::Network(f) => network::submit(f),
        TextFieldId::Devices(f) => devices::submit(f),
        TextFieldId::NewMachine(f) => new_machine::submit(f),
        TextFieldId::Dialogs(f) => dialogs::submit(f),
        _ => None,
    }
}
