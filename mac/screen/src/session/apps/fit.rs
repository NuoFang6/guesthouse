// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

// Keep Kosmodrom at the user's resolution and DPI. A display change can
// change Windows' DPI and the requested packing size yet again. Only fit
// on arrival or make room when the user explicitly selects a covered
// window. Never constrain a manual resize or resize a dialog, popup or minimized window.
// A helper that renames its windows with every line would have them fitted each time.
pub(super) struct Fits {
    pub(super) left: f64,
    pub(super) at: Instant,
}

impl Fits {
    pub(super) const AT_ONCE: f64 = 8.0;
    pub(super) const A_SECOND: f64 = 2.0;

    pub(super) fn new(now: Instant) -> Self {
        Self { left: Self::AT_ONCE, at: now }
    }

    pub(super) fn allow(&mut self, now: Instant) -> bool {
        let more = now.saturating_duration_since(self.at).as_secs_f64() * Self::A_SECOND;
        self.left = (self.left + more).min(Self::AT_ONCE);
        self.at = now;
        let allowed = self.left >= 1.0;
        self.left -= f64::from(allowed);
        allowed
    }
}

pub(super) fn fit_row(screen: Size, cells: &[cells::Cell], scale: u32, came: &[&str]) -> Vec<Request> {
    let mut main: Vec<_> = cells
        .iter()
        .filter(|c| !c.popup && c.owner.is_empty() && c.state != cells::State::Minimized)
        .collect();
    if main.len() < 2
        || main.len() > layout::MAX_WINDOWS
        || !main.iter().any(|c| c.state == cells::State::Covered || c.overflow)
        || main.iter().any(|c| !(1..=8192).contains(&c.frame.w) || !(1..=screen.h).contains(&c.frame.h))
    {
        return vec![];
    }
    // Reserve fixed widths first. Small windows keep their width and leave
    // the rest for larger ones. The allowance includes the helper's cell gap.
    pub(super) const ALLOWANCE: i32 = 8;
    let percent = scale.clamp(100, 500) as i32;
    let count = main.len() as i32;
    let mut free = screen.w - ALLOWANCE * count;
    let minimum = if count == 2 { 320 } else { 320 * percent / 100 };
    main.sort_by_key(|c| (c.resizable, c.frame.w));
    let mut row = None;
    for (i, c) in main.iter().enumerate() {
        let w = free / (count - i as i32);
        if c.resizable && c.frame.w > w {
            row = Some(w);
            break;
        }
        free -= c.frame.w;
    }
    let Some(row) = row else { return vec![] };
    // Where their heights allow more than one row, the windows can stay wider. The helper has them
    // in the order of the layout, and keeps clear of the taskbar.
    let points = |n: i32| n * percent / 100;
    let largest = |may: &dyn Fn(&cells::Cell) -> bool, least: i32| {
        let windows: Vec<_> = cells
            .iter()
            .filter(|c| main.iter().any(|m| m.id == c.id))
            .map(|c| pack::Window { w: c.frame.w + ALLOWANCE, h: c.frame.h + ALLOWANCE, may: may(c) })
            .collect();
        pack::largest(&windows, screen.w, screen.h - points(48), least + ALLOWANCE, points(480))
            .map(|(w, h)| (w - ALLOWANCE, h - ALLOWANCE))
    };
    // The window that came last gives way, and those already open stay as they are. When it would
    // become too small for that, all of them share.
    // The helper may call a new window covered at first, and only later the one without room.
    let newest = |c: &cells::Cell| c.overflow || came.contains(&c.id.as_str());
    let last = largest(&|c| c.resizable && newest(c), points(640));
    let size = last.or_else(|| {
        let row = (row >= minimum).then_some((row, screen.h));
        largest(&|c| c.resizable, minimum).filter(|size| row.is_none_or(|row| size.0 > row.0)).or(row)
    });
    let Some((w, h)) = size else { return vec![] };
    main.iter()
        .filter(|c| c.resizable && (newest(c) || last.is_none()) && (c.frame.w > w || c.frame.h > h))
        .map(|c| Request::Resize { id: c.id.clone(), w: c.frame.w.min(w), h: c.frame.h.min(h) })
        .collect()
}

pub(super) fn reveal_for_focus(screen: Size, cells: &[cells::Cell], scale: u32, id: &str) -> Vec<Request> {
    if cells.iter().any(|c| c.id == id && !c.popup && c.owner.is_empty() && c.state == cells::State::Covered)
    {
        fit_row(screen, cells, scale, &[id])
    } else {
        vec![]
    }
}
