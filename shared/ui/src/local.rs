//! What only the window knows: how big it is, which menu is open, whether All Machines shows. The
//! host hears none of it, so it changes through [`Local`] and not through a `UiAction`.

use crate::color_picker::Picker;
use crate::model::UiAction;

/// Below this height the pages and the machine bar pull together.
const SHORT: f32 = 600.0;
/// Below this width Overview's right column narrows.
const NARROW: f32 = 1010.0;
/// The title bar's height, with the line under it.
pub(crate) const TITLE_BAR: f32 = 52.0;

/// The menus that open from a button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuKind {
    /// The title bar's `···`. The host opens and closes it (`AppModel::more_menu_open`).
    App,
    /// The machine's own `···` on Overview.
    Machine,
    /// Shut Down's.
    Power,
    /// The title bar's list of machines, while the machine bar is off.
    Switch,
    /// A custom colour's picker, in Settings.
    Color,
}

/// The machines All Machines lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    All,
    Running,
    Off,
}

impl Filter {
    pub const ALL: [Self; 3] = [Self::All, Self::Running, Self::Off];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Running => "Running",
            Self::Off => "Off",
        }
    }
}

/// A change of the window's own state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Local {
    /// Opens this menu, or closes it if it is open.
    Menu(MenuKind),
    CloseMenu,
    /// Opens the machine's Activity Log, or closes it.
    Log(bool),
    Filter(Filter),
    /// Opens the picker of a custom colour.
    Picker(Picker),
    /// Its colour, as the pointer moves over it; the host hears it once the button is let go.
    Pick(Picker),
    Picked,
}

/// What a control does: something for the host, or for the window alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    Send(UiAction),
    Window(Local),
}

/// The room a page has, and what follows from it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Room {
    pub width: f32,
    pub height: f32,
    /// The machine bar floats over the page's foot.
    pub bar: bool,
}

/// The least height at the foot of the window that says something of what follows the stage.
const WORTH_SHOWING: f32 = 120.0;
/// The space under the stage where what follows shows.
const UNDER_STAGE: f32 = 26.0;

/// The height a page's news of the app takes, with the space under it.
pub(crate) const NEWS: f32 = 62.0;

impl Room {
    pub fn short(self) -> bool {
        self.height < SHORT
    }

    pub fn narrow(self) -> bool {
        self.width < NARROW
    }

    /// The page's space over its first line.
    pub fn top(self) -> f32 {
        if self.short() { 14.0 } else { 18.0 }
    }

    /// The space between a page's parts.
    pub fn gap(self) -> f32 {
        if self.short() { 10.0 } else { 14.0 }
    }

    /// The height of a page's head.
    pub fn head(self) -> f32 {
        if self.short() { 51.0 } else { 55.0 }
    }

    /// The machine bar's distance from the window's foot.
    pub fn under_bar(self) -> f32 {
        if self.short() { 10.0 } else { 14.0 }
    }

    /// The space a page leaves at its foot, for the machine bar where it shows.
    pub fn end(self) -> f32 {
        match (self.bar, self.short()) {
            (true, true) => 64.0,
            (true, false) => 72.0,
            (false, true) => 16.0,
            (false, false) => 24.0,
        }
    }

    /// Where a note over the page's foot sits, clear of the machine bar.
    pub fn note(self) -> f32 {
        match (self.bar, self.short()) {
            (true, true) => 66.0,
            (true, false) => 72.0,
            (false, _) => 20.0,
        }
    }

    /// Overview's right column.
    pub fn side(self) -> f32 {
        if self.narrow() { 262.0 } else { 304.0 }
    }

    /// The height of Overview's stage, so that the page fits the window without scrolling where it
    /// can. `above` is what else stands over it.
    pub fn stage(self, above: f32) -> f32 {
        let left = self.left(above);
        let wide = self.width - 48.0 - 16.0 - self.side();
        let tallest = wide / if self.narrow() { 1.08 } else { 1.36 };
        left.min(tallest).max(self.stage_least()).round()
    }

    /// The stage is no lower than this, which the cards beside it need: the page scrolls instead.
    fn stage_least(self) -> f32 {
        if self.short() { 297.0 } else { 332.0 }
    }

    /// Whether Overview fits the window without scrolling with `above` over it.
    pub fn fits(self, above: f32) -> bool {
        self.left(above) >= self.stage_least()
    }

    /// The space under the stage, before what follows it. What follows starts where the window ends,
    /// so that no sliver of it shows behind the machine bar, unless the stage is as tall as it gets
    /// and leaves room to show it.
    pub fn fold(self, above: f32) -> f32 {
        let spare = (self.left(above) - self.stage(above)).max(0.0);
        if spare < WORTH_SHOWING { self.end() + spare } else { UNDER_STAGE }
    }

    /// What the window leaves for the stage.
    fn left(self, above: f32) -> f32 {
        self.height - self.top() - self.head() - self.gap() - self.end() - above
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(width: f32, window: f32, bar: bool) -> Room {
        Room { width, height: window - TITLE_BAR, bar }
    }

    /// What Overview needs is all on the page in the smallest window and in the one it opens at.
    #[test]
    fn overview_fits_without_scrolling() {
        for (width, height) in [(900.0, 580.0), (1160.0, 740.0), (1600.0, 1000.0)] {
            for bar in [true, false] {
                let r = room(width, height, bar);
                let used = r.top() + r.head() + r.gap() + r.stage(0.0) + r.end();
                assert!(used <= r.height + 1.0, "{width}×{height} bar={bar}: {used} of {}", r.height);
            }
        }
    }

    #[test]
    fn a_tall_window_does_not_stretch_the_stage() {
        let r = room(1160.0, 1600.0, true);
        assert!(r.stage(0.0) < 600.0, "{}", r.stage(0.0));
        assert_eq!(r.fold(0.0), UNDER_STAGE, "and what follows shows under it");
    }

    #[test]
    fn what_follows_the_stage_shows_well_or_not_at_all() {
        for height in (580..1600).map(|h| h as f32) {
            let r = room(1015.0, height, true);
            let shown = r.height - (r.top() + r.head() + r.gap() + r.stage(0.0) + r.fold(0.0));
            assert!(shown < 1.0 || shown > WORTH_SHOWING, "{height}: {shown}");
        }
    }
}
