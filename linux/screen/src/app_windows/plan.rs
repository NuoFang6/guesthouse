//! What the viewer does about what the helper and the user say, as plain functions: which host window
//! a change opens, updates or closes, which request an event gives, and where a point of a host
//! surface goes in the guest. No toolkit in here, so it is all tested without a display.

use guesthouse_app_core::app_windows::{
    Cell, Change, Desktop, Fields, Model, Point, Request, Size, State, Surface, guest_point, nearest_step,
};
use guesthouse_app_core::input::TABLET_RANGE;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// What a cell is shown as on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hosting {
    /// A toplevel of its own.
    Window,
    /// A popup surface against its parent's.
    Popup,
    /// Nothing: it is hidden under an overflow cell, or its parent is not shown.
    Not,
}

/// How `cell` is shown, given whether the cell it names as its parent is shown (for a popup).
pub fn hosting(cell: &Cell, parent_hosted: bool) -> Hosting {
    match (cell.popup, cell.state) {
        (false, State::Shown | State::Minimized) => Hosting::Window,
        (true, State::Shown) if parent_hosted => Hosting::Popup,
        _ => Hosting::Not,
    }
}

/// One thing for the viewer to do to its host windows. Steps are in the order the changes came, so a
/// restarted helper's reused id is closed and then opened again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The helper started again: every host window goes, and the ones that follow are new.
    Restart,
    Open(String),
    /// With the popups that hang on it.
    Close(String),
    Update {
        id: String,
        what: Fields,
    },
    Screen(Size),
    Desktop(Desktop),
}

/// The steps for `changes`, which the model has taken already. `hosted` is what the viewer shows now:
/// id to whether it is a popup. It is brought up to date as the steps are made.
pub fn steps(changes: &[Change], model: &Model, hosted: &mut BTreeMap<String, bool>) -> Vec<Step> {
    let mut steps = Vec::new();
    for change in changes {
        match change {
            Change::Restarted => {
                hosted.clear();
                steps.push(Step::Restart);
            }
            Change::Added(cell) => open_if_shown(&cell.id, model, hosted, &mut steps),
            Change::Changed { id, what } => {
                let Some(cell) = model.get(id) else { continue };
                let parent_hosted = hosted.contains_key(&cell.parent);
                let wanted = hosting(cell, parent_hosted);
                let there = hosted.contains_key(id);
                match (there, wanted) {
                    (false, Hosting::Not) => {}
                    (false, _) => open_if_shown(id, model, hosted, &mut steps),
                    (true, Hosting::Not) => close(id, model, hosted, &mut steps),
                    (true, wanted) => {
                        // A window that became a popup or the other way is another kind of host window.
                        if hosted.get(id).copied() != Some(wanted == Hosting::Popup) {
                            close(id, model, hosted, &mut steps);
                            open_if_shown(id, model, hosted, &mut steps);
                        } else if what.any() {
                            steps.push(Step::Update { id: id.clone(), what: *what });
                        }
                    }
                }
            }
            Change::Removed(cell) => {
                if hosted.contains_key(&cell.id) {
                    close(&cell.id, model, hosted, &mut steps);
                }
            }
            Change::Screen(size) => steps.push(Step::Screen(*size)),
            Change::Desktop(desktop) => steps.push(Step::Desktop(*desktop)),
            // The hub reads Windows' scale and the screen it needs from the model after each look.
            Change::Display(_) => {}
        }
    }
    steps
}

/// Closes the host window, which takes the popups that hang on it, and on them, with it: they are not
/// hosted any more either, so they open again when the window does.
fn close(id: &str, model: &Model, hosted: &mut BTreeMap<String, bool>, steps: &mut Vec<Step>) {
    forget_with_popups(id, model, hosted);
    steps.push(Step::Close(id.to_owned()));
}

fn forget_with_popups(id: &str, model: &Model, hosted: &mut BTreeMap<String, bool>) {
    if hosted.remove(id).is_none() {
        return;
    }
    let popups: Vec<String> = model.popups_of(id).map(|popup| popup.id.clone()).collect();
    for popup in popups {
        forget_with_popups(&popup, model, hosted);
    }
}

/// Opens the cell if the model has it and it is to be shown, and then its popups that were waiting
/// for it.
fn open_if_shown(id: &str, model: &Model, hosted: &mut BTreeMap<String, bool>, steps: &mut Vec<Step>) {
    let Some(cell) = model.get(id) else { return };
    let kind = hosting(cell, hosted.contains_key(&cell.parent));
    if kind == Hosting::Not || hosted.contains_key(id) {
        return;
    }
    hosted.insert(id.to_owned(), kind == Hosting::Popup);
    steps.push(Step::Open(id.to_owned()));
    let waiting: Vec<String> = model.popups_of(id).map(|popup| popup.id.clone()).collect();
    for popup in waiting {
        open_if_shown(&popup, model, hosted, steps);
    }
}

/// Where the host window is as far as the guest's state of the window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Up,
    /// Asked to minimize, and not yet seen to go out of sight.
    Minimizing,
    /// Minimized for the guest. Coming back means the user brought it back.
    Minimized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Nothing,
    Minimize,
    /// Bring the host window back, because the guest's came back without it.
    Present,
}

/// What the guest's window being in `state` means for a host window that is `presence`.
pub fn follow_guest_state(presence: Presence, state: State) -> (Presence, Order) {
    match (presence, state) {
        (Presence::Up, State::Minimized) => (Presence::Minimizing, Order::Minimize),
        (Presence::Minimizing | Presence::Minimized, State::Shown) => (Presence::Up, Order::Present),
        (presence, _) => (presence, Order::Nothing),
    }
}

/// What the guest is to be told of a change of the host window's visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostChange {
    Nothing,
    /// The user brought a minimized window back.
    Restore,
}

/// What the host window's activity and visibility mean. Only the guest's own minimize is followed:
/// a window the guest minimized that the user brings back is restored in the guest. A host window
/// that goes out of sight with nothing asked of it never changes the guest's window. Wayland has no
/// minimized state for a client to read (xdg_toplevel's states have none), and `suspended` is the same
/// for a minimize, a locked screen, another virtual desktop, a window covered whole or a monitor that
/// is off: taking it for a minimize minimized every guest window when the screen was locked.
pub fn follow_host_state(presence: Presence, active: bool, suspended: bool) -> (Presence, HostChange) {
    match presence {
        Presence::Minimizing if !active || suspended => (Presence::Minimized, HostChange::Nothing),
        Presence::Minimized if active && !suspended => (Presence::Up, HostChange::Restore),
        presence => (presence, HostChange::Nothing),
    }
}

/// The host window that `cell`'s host window is kept over: that of the window that owns it in the
/// guest, a program's window for its dialog, when that one is hosted as a window (`hosted` as in
/// `steps`). The compositor then keeps the dialog over it, and a tiling one lets it float.
pub fn owner_window<'a>(cell: &'a Cell, hosted: &BTreeMap<String, bool>) -> Option<&'a str> {
    let owner = cell.owner.as_str();
    (!cell.popup && !owner.is_empty() && owner != cell.id && hosted.get(owner) == Some(&false))
        .then_some(owner)
}

/// The hosted windows that `id`'s host window is to be kept under, now that it is there again: the
/// ones the guest says it owns.
pub fn owned_windows(id: &str, model: &Model, hosted: &BTreeMap<String, bool>) -> Vec<String> {
    model
        .windows()
        .filter(|cell| cell.owner == id && hosted.get(&cell.id) == Some(&false))
        .filter(|cell| owner_window(cell, hosted).is_some())
        .map(|cell| cell.id.clone())
        .collect()
}

/// The request that tells the guest a host window got the focus, if it has not been told already.
/// Never for a popup: a change of the foreground window closes the menu the user is looking at.
pub fn focus_request(already: Option<&str>, cell: &Cell) -> Option<Request> {
    (!cell.popup && already != Some(cell.id.as_str())).then(|| Request::Focus { id: cell.id.clone() })
}

/// How long the focused window must stay on a monitor that asks for another step before Windows is
/// asked for it. Every change makes each program in the guest lay itself out again.
pub const SCALE_STILL: Duration = Duration::from_millis(1000);
/// How long an asked step that Windows has not taken is left before it is asked for again.
pub const SCALE_ASK_AGAIN: Duration = Duration::from_secs(10);
/// How long a step Windows is not at yet counts as on its way: see [`ScaleFollow::pending`].
pub const SCALE_PENDING: Duration = Duration::from_secs(5);

/// Windows' scale follows the monitor of the host window that has the focus: it has one scale for its
/// one screen, and the monitor the user works on is the one it should be right for. The other monitors
/// show their windows at the size Windows means, scaled by the compositor, until one of their windows
/// gets the focus.
#[derive(Debug, Default)]
pub struct ScaleFollow {
    /// The step the focused window's monitor asks for, and since when.
    wanted: Option<(u32, Instant)>,
    /// The step last asked for, and when.
    asked: Option<(u32, Instant)>,
    /// The link to the helper has just come up and nothing was asked on it yet.
    fresh: bool,
}

/// The monitor scale Windows is to follow: that of the window that has, or last had, the focus; with
/// none, the scale most of the windows are on; with no window on a surface yet, the largest
/// monitor's (`largest_monitor`). Windows needs a right percentage also when nothing has the focus:
/// a new screen mode makes it work its percentage out again, and the screen may be locked.
pub fn scale_to_follow(focused: Option<f64>, windows: &[f64], largest_monitor: Option<f64>) -> Option<f64> {
    if focused.is_some() {
        return focused;
    }
    let mut counted: Vec<(f64, usize)> = Vec::new();
    for scale in windows {
        match counted.iter_mut().find(|(seen, _)| (seen - scale).abs() < 1e-6) {
            Some((_, count)) => *count += 1,
            None => counted.push((*scale, 1)),
        }
    }
    // The first of the most common, so the answer does not change while nothing does.
    let most = counted.iter().map(|(_, count)| *count).max();
    counted.iter().find(|(_, count)| Some(*count) == most).map(|(scale, _)| *scale).or(largest_monitor)
}

impl ScaleFollow {
    /// The link to the helper came up. The first step is then asked for with no wait, and also when
    /// Windows has it already: the helper holds the windows back until it has heard the host's step, so
    /// that each opens at the size it keeps, and it keeps Windows at a step it was told.
    pub fn link_up(&mut self) {
        self.fresh = true;
        self.asked = None;
    }

    /// The guest's screen changed: Windows works its percentage out again for the new mode, and may
    /// have dropped the step asked for before, so it is asked again without the usual wait.
    pub fn screen_changed(&mut self) {
        self.asked = None;
    }

    /// Whether Windows is on its way to another step: the monitor asks for one it is not at, and has
    /// not for long. A window's size in the guest's pixels is then about to be another, and one asked
    /// for now is wrong a second later: as a monitor went from 1.75 to 1.25 its windows got back the
    /// height they had lost, the guest was asked for that at 175 %, 2669x1496, and with no room for
    /// such windows the host's closed and opened again (measured).
    pub fn pending(&self, guest: u32, now: Instant) -> bool {
        self.wanted.is_some_and(|(step, since)| step != guest && now.duration_since(since) < SCALE_PENDING)
    }

    /// The step to ask Windows for now, if any. `focus_scale` is the scale of the surface of the window
    /// that has the focus (`None` when no host window has it, which leaves Windows as it is), `guest` is
    /// Windows' percentage now and `offered` the steps it offers (empty: the helper takes no scale).
    pub fn look(
        &mut self,
        focus_scale: Option<f64>,
        guest: u32,
        offered: &[u32],
        now: Instant,
    ) -> Option<u32> {
        let step = focus_scale.and_then(|scale| nearest_step(scale, offered))?;
        if self.wanted.is_none_or(|(wanted, _)| wanted != step) {
            self.wanted = Some((step, now));
        }
        let (_, since) = self.wanted?;
        if !std::mem::take(&mut self.fresh) {
            if step == guest || now.duration_since(since) < SCALE_STILL {
                return None;
            }
            if self.asked.is_some_and(|(asked, at)| asked == step && now.duration_since(at) < SCALE_ASK_AGAIN)
            {
                return None;
            }
        }
        self.asked = Some((step, now));
        Some(step)
    }
}

/// How long the windows keep the frame they have once the guest's frames and the screen the helper laid
/// its cells out on agree again, and how long at most: see [`BetweenModes`].
pub const MODE_SETTLE: Duration = Duration::from_millis(150);
pub const MODE_MOST: Duration = Duration::from_secs(4);
/// How long a frame left out between two modes has to be the newest before it is shown. Not sooner:
/// shown the moment the wait ended it was one of the black ones, a quarter second before the frame that
/// followed.
pub const LEFT_OUT_STILL: Duration = Duration::from_millis(500);
/// Windows can begin a mode with one or two black frames and send the next 1.7 seconds later, mostly at
/// the first change after a start (measured on an NVIDIA and an AMD card). They come close together, and
/// when it goes on drawing there are more after this time. So frames that all came this soon are taken
/// for the black ones, and the windows keep the picture they have for the longer time.
pub const FIRST_FRAMES: Duration = Duration::from_millis(100);
pub const BLACK_STILL: Duration = Duration::from_millis(2200);

/// The guest between two modes of its screen. Windows takes its monitor away for the change, and the
/// frames of that time are black or of a screen the cells were not laid out on: every app window was
/// black for a second and a half each time a program opened beside another (measured, 6 of 40 pictures
/// taken 240 ms apart). A frame whose size is not the helper's screen is one of those, and is left out,
/// so each window stands still with the frame it has; so are the frames of the moment after they agree
/// again, in which the helper puts its pictures in place.
#[derive(Debug, Default, Clone, Copy)]
pub struct BetweenModes {
    /// Since when the frames and the helper's screen disagree.
    since: Option<Instant>,
    /// Since when they agree again.
    agreed: Option<Instant>,
    /// Frames are shown although they still disagree, as that has lasted for `MODE_MOST`.
    gave_up: bool,
    /// The scale request number and the layout the host had when it asked Windows for another
    /// scale with windows open. Until another layout comes the cells are those of the old scale,
    /// and the frames already of the new one: each window showed a part of some other for two
    /// seconds (measured, 125 to 150 %).
    scaling: Option<(u64, Option<u64>)>,
    /// The newest frame and those before it of the same size.
    same: Option<SameSize>,
}

#[derive(Debug, Clone, Copy)]
struct SameSize {
    size: Size,
    first: Instant,
    last: Instant,
    /// They follow a change of the screen, and are not what a viewer that has just started finds.
    follows_change: bool,
}

impl BetweenModes {
    /// Whether the guest is not between two modes, as far as the frames have shown.
    pub fn is_still(&self) -> bool {
        self.since.is_none()
    }

    /// Whether the frame the windows have is of the layout before this one: the time between two
    /// modes or scales, in which frames are left out. A cell of the new layout cuts that frame wrong
    /// (measured at a change of the monitor's scale: each window showed the end of itself and the
    /// start of its neighbour for a second), so its cut stays until a frame is shown again. Not
    /// for longer than `MODE_MOST`, whether or not a frame comes to end that time, unless one of the
    /// new screen is there and has yet to be shown.
    pub fn leaves_out(&self, now: Instant) -> bool {
        let is_held = self.agreed.is_some()
            && self.same.is_some_and(|same| now.duration_since(same.last) < self.still_for(now));
        self.since.is_some_and(|since| is_held || now.duration_since(since) < MODE_MOST)
    }

    /// Windows was asked for another scale while the host had this layout and windows to show.
    pub fn scale_asked(&mut self, request: u64, layout: Option<u64>, now: Instant) {
        self.scaling = Some((request, layout));
        self.since.get_or_insert(now);
        self.agreed = None;
    }

    /// The layout the host has now: another than at the ask is the one for the new scale.
    pub fn layout_is(&mut self, layout: Option<u64>) {
        if self.scaling.is_some_and(|(_, asked)| asked != layout) {
            self.scaling = None;
        }
    }

    /// A request failed or was refused; end the scale wait only if it was the outstanding scale ask.
    pub fn scale_refused(&mut self, request: u64) {
        if self.scaling.is_some_and(|(asked, _)| asked == request) {
            self.scaling = None;
        }
    }

    /// The helper named another screen. The frames of it may all come after this, with none of the
    /// old screen between, and the first of them was then shown at once: a window that opened just
    /// then faded in dark, the helper's overlay still at its old width in it (seen once in 20
    /// screens, a second program at 3840x2160 and 1.3).
    pub fn screen_changed(&mut self, now: Instant) {
        self.since.get_or_insert(now);
        self.agreed = None;
    }

    /// A frame of this size came then.
    pub fn frame_came(&mut self, size: Size, at: Instant) {
        self.same = Some(match self.same {
            Some(same) if same.size == size => SameSize { last: at, ..same },
            before => {
                let follows_change = before.is_some() || self.since.is_some();
                SameSize { size, first: at, last: at, follows_change }
            }
        });
    }

    /// Whether the newest frame can be one of the black ones a mode begins with. One that has been the
    /// newest for long enough is what the screen shows.
    pub fn may_be_black(&self, now: Instant) -> bool {
        self.same.is_none_or(|same| {
            same.follows_change
                && same.last.duration_since(same.first) < FIRST_FRAMES
                && now.duration_since(same.last) < BLACK_STILL
        })
    }

    /// How long a frame that was left out has to be the newest before it is shown.
    pub fn still_for(&self, now: Instant) -> Duration {
        if self.may_be_black(now) { BLACK_STILL } else { LEFT_OUT_STILL }
    }

    /// Whether a frame of this size, with the helper's screen as it is, is left out.
    pub fn holds(&mut self, frame: Size, screen: Size, now: Instant) -> bool {
        if frame != screen || self.scaling.is_some() {
            self.agreed = None;
            let since = *self.since.get_or_insert(now);
            let held = now.duration_since(since) < MODE_MOST;
            if !held {
                self.scaling = None;
                self.gave_up = true;
            }
            return held;
        }
        if self.since.is_none() {
            return false;
        }
        let agreed = *self.agreed.get_or_insert(now);
        if self.gave_up || now.duration_since(agreed) >= MODE_SETTLE {
            *self = Self { same: self.same, ..Self::default() };
            return false;
        }
        true
    }
}

/// How long a window that opened waits for a frame from after it was there, while Windows draws. One
/// that is drawn once and then stands still is in the frame before, and no other comes for it.
pub const OWN_PICTURE: Duration = Duration::from_millis(300);
/// But not in a frame that came this long before the helper told of the window. A Windows that has just
/// started can take a second to draw its first program.
pub const DRAWN_BEFORE: Duration = Duration::from_secs(1);

/// Whether a window waits on for a picture. `before` is how long before the window the newest frame
/// came, and nothing when it came after it. One that was there when the viewer started is in any frame.
pub fn waits_for_picture(
    is_new: bool,
    open_for: Duration,
    before: Option<Duration>,
    may_be_black: bool,
) -> bool {
    let Some(before) = before else { return false };
    may_be_black || is_new && (open_for < OWN_PICTURE || before > DRAWN_BEFORE)
}

/// How long the screen the guest needs must stay the same before a larger one is set: a window being
/// dragged larger in the guest asks for many.
pub const GROW_STILL: Duration = Duration::from_millis(500);
/// The same for a need that had not changed for [`CALM`] and is no window being dragged: a program was
/// opened, and its window waits for the room.
pub const GROW_OPENED: Duration = Duration::from_millis(100);
pub const CALM: Duration = Duration::from_secs(1);
/// And before a smaller one is: each new size takes Windows' monitor away for a moment and lays every
/// window out again, so a window closed and opened again soon should not cost two.
pub const SHRINK_STILL: Duration = Duration::from_secs(5);
/// A size asked for that the guest has not taken is asked for again after this.
pub const SIZE_ASK_AGAIN: Duration = Duration::from_secs(15);
/// The longest a window that opens waits for the screen that was asked for. Windows had most of them
/// within two seconds (106 changes in one night's log).
pub const CHANGE_MOST: Duration = Duration::from_millis(2500);

/// Nobody picks the guest's screen: it is what the helper says its windows need, which it works out
/// between the floor and the ceiling the host gave it.
#[derive(Debug, Default)]
pub struct SizeFollow {
    seen: Option<(Size, Instant)>,
    /// The need changed after it had been the same for a while.
    calm: bool,
    asked: Option<(Size, Instant)>,
    /// The screen has been what the helper needs, so the time of the first size is over.
    has_fitted: bool,
}

impl SizeFollow {
    /// The size to set now, if any, given what the helper needs, the screen it has, and whether the user
    /// is sizing a window.
    pub fn look(&mut self, need: Option<Size>, screen: Size, sizing: bool, now: Instant) -> Option<Size> {
        let need = need.filter(|need| need.w > 0 && need.h > 0)?;
        if self.seen.is_none_or(|(seen, _)| seen != need) {
            self.calm = self.seen.is_none_or(|(_, since)| now.duration_since(since) >= CALM);
            self.seen = Some((need, now));
        }
        let (_, since) = self.seen?;
        if need == screen {
            self.has_fitted = true;
            return None;
        }
        if self.asked.is_some_and(|(asked, at)| asked == need && now.duration_since(at) < SIZE_ASK_AGAIN) {
            return None;
        }
        let wait = match need.w > screen.w || need.h > screen.h {
            true if self.calm && !sizing => GROW_OPENED,
            true => GROW_STILL,
            // The first size is set before the first window is there, if it can be: Windows shows black
            // for a second after it, and with the longer wait that was under the window (seen).
            false if self.is_first() && !sizing => GROW_OPENED,
            false => SHRINK_STILL,
        };
        if now.duration_since(since) < wait {
            return None;
        }
        self.asked = Some((need, now));
        Some(need)
    }

    /// Whether no size was asked for yet, nor was the screen ever right without.
    fn is_first(&self) -> bool {
        self.asked.is_none() && !self.has_fitted
    }

    /// Whether another screen is on its way. Windows shows black from some moment before the frames
    /// have the new size, so a window that is about to come up waits: put up then, it was black for a
    /// quarter of a second (seen with the first two programs after a start). A smaller one that has yet
    /// to be asked for is seconds away, except the first.
    pub fn is_changing(&self, screen: Size, now: Instant) -> bool {
        let Some((need, seen)) = self.seen.filter(|(need, _)| *need != screen) else { return false };
        let since = match self.asked {
            Some((asked, at)) if asked == need => at,
            _ if need.w > screen.w || need.h > screen.h || self.is_first() => seen,
            _ => return false,
        };
        now.duration_since(since) < CHANGE_MOST
    }
}

/// The guest point for a point of a host surface. `offset` is how far the part of the cell that is
/// on the screen starts inside the cell, which is nothing unless the cell hangs over the screen's top
/// or left edge.
pub fn point_for(cell: &Cell, surface: Surface, offset: Point, x: f64, y: f64, screen: Size) -> Point {
    guest_point(cell, surface, x + f64::from(offset.x), y + f64::from(offset.y), screen)
}

/// The tablet's value for a pixel of the guest's screen: the middle of the pixel, so that the guest,
/// which takes the whole part, lands on it.
pub fn tablet_value(pixel: i32, side: i32) -> i64 {
    ((f64::from(pixel) + 0.5) * TABLET_RANGE as f64 / f64::from(side.max(1))) as i64
}

#[cfg(test)]
mod tests;
