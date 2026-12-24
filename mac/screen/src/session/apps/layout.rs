// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Limits for the Mac viewer. A layout is a single snapshot, including the input map.
//! Never apply just a prefix of it or create a window for a crop Metal would skip.
use super::{cells, control};
use cells::{Layout, Size, State};
use std::collections::HashSet;
use std::io;
use std::time::Instant;

pub(super) const MAX_WINDOWS: usize = 32;
const MAX_SIDE: i32 = 8192;
// The largest desktop twice: windows lie side by side on it, menus and dialogs on top.
const MAX_PIXELS: i64 = 2 * 5120 * 2880;

fn valid_handle(id: &str) -> bool {
    !id.starts_with('0') && id.bytes().all(|c| c.is_ascii_digit()) && id.parse::<i64>().is_ok()
}

/// How many Mac windows a helper may have opened lately. Each costs AppKit tens of
/// milliseconds on the main thread, and a helper that renumbers its windows with every line
/// would keep the viewer busy with nothing else. Three full layouts at once and eight windows a
/// second after that leave room for every menu and dialog a person can open.
pub(super) struct Opened {
    count: f64,
    at: Instant,
}

impl Opened {
    const AT_ONCE: f64 = 3.0 * MAX_WINDOWS as f64;
    const A_SECOND: f64 = 8.0;

    pub fn new(now: Instant) -> Self {
        Self { count: 0.0, at: now }
    }

    /// Counts the windows `layout` makes the viewer open: new handles, and known ones that
    /// changed their process or turned into a popup or back.
    pub fn add(&mut self, model: &cells::Model, layout: &Layout, now: Instant) -> io::Result<()> {
        let opened = layout
            .cells
            .iter()
            .filter(|c| c.state != State::Covered)
            .filter(|c| model.get(&c.id).is_none_or(|old| old.pid != c.pid || old.popup != c.popup))
            .count();
        let settled = now.saturating_duration_since(self.at).as_secs_f64() * Self::A_SECOND;
        self.count = (self.count - settled).max(0.0) + opened as f64;
        self.at = now;
        if self.count > Self::AT_ONCE {
            return Err(io::ErrorKind::QuotaExceeded.into());
        }
        Ok(())
    }
}

pub(super) fn screen(size: Size) -> bool {
    (1..=MAX_SIDE).contains(&size.w) && (1..=MAX_SIDE).contains(&size.h)
}

fn is_explorer_class(cls: &str) -> bool {
    cls == "CabinetWClass" || cls == "ExploreWClass"
}

pub(crate) fn prepare(layout: &mut Layout) -> io::Result<HashSet<String>> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    if !screen(layout.screen) || layout.cells.len() > MAX_WINDOWS {
        return Err(bad());
    }
    let mut ids = HashSet::new();
    let mut explorers = HashSet::new();
    let mut drop_menus = HashSet::new();
    let mut pixels = 0;
    let mut focused = false;
    for c in &mut layout.cells {
        if !valid_handle(&c.id)
            || !ids.insert(c.id.clone())
            || [&c.owner, &c.parent].iter().any(|id| !id.is_empty() && !valid_handle(id))
        {
            return Err(bad());
        }
        c.title = control::label(&c.title);
        c.exe = control::label(c.exe.rsplit(['/', '\\']).next().unwrap_or_default());
        // Match a recent icon by the full program identity where possible.
        c.app = control::label(&c.app);
        c.name = control::label(&c.name); // Match a recent icon, never a launch.
        if !c.popup && is_explorer_class(&c.cls) {
            explorers.insert(c.id.clone());
        }
        c.cls = String::new();
        if c.state != State::Shown {
            c.cell = Default::default();
            c.focus = false;
            continue;
        }
        let r = c.cell;
        // Charge the whole message before dropping any menu, including its focus.
        pixels += i64::from(r.w.max(0)) * i64::from(r.h.max(0));
        if pixels > MAX_PIXELS || (focused && c.focus) {
            return Err(bad());
        }
        focused |= c.focus;
        // An older helper puts even a monitor-sized overflow picture after
        // the taskbar. Its right or bottom edge can lie past the scanout.
        if !c.popup && c.overflow && r.x >= 0 && r.y >= 0 && r.w <= layout.screen.w && r.h <= layout.screen.h
        {
            c.cell.w = r.w.min(layout.screen.w - r.x);
            c.cell.h = r.h.min(layout.screen.h - r.y);
        }
        let r = c.cell;
        if r.x < 0
            || r.y < 0
            || r.w <= 0
            || r.h <= 0
            || r.w > layout.screen.w - r.x
            || r.h > layout.screen.h - r.y
            || !(1..=MAX_SIDE).contains(&c.frame.w)
            || !(1..=MAX_SIDE).contains(&c.frame.h)
            || cells::crop(c.frame, layout.screen).is_none()
            || !(-MAX_SIDE..=MAX_SIDE).contains(&c.rel.x)
            || !(-MAX_SIDE..=MAX_SIDE).contains(&c.rel.y)
        {
            // Older helpers can lose a menu's spot while the work area changes.
            if !c.popup {
                return Err(bad());
            }
            drop_menus.insert(c.id.clone());
        }
    }
    // A borderless menu belongs to a visible window, possibly through other menus.
    'menus: for c in layout.cells.iter().filter(|c| c.popup && c.state == State::Shown) {
        let mut current = c;
        for _ in 0..8 {
            let Some(parent) = layout
                .cells
                .iter()
                .find(|p| p.id == current.parent && p.state == State::Shown)
                .filter(|p| !drop_menus.contains(&p.id))
            else {
                drop_menus.insert(c.id.clone());
                continue 'menus;
            };
            current = parent;
            if !current.popup {
                break;
            }
        }
        if current.popup {
            return Err(bad());
        }
    }
    layout.cells.retain(|c| !drop_menus.contains(&c.id));
    explorers.retain(|id| !drop_menus.contains(id));
    Ok(explorers)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Layout {
        let line = include_str!("../../../../../linux/app-core/tests/app_windows_lines/helper-lines.jsonl")
            .lines()
            .nth(2)
            .unwrap();
        let cells::GuestMessage::Layout(layout) =
            cells::parse_guest_line(line, cells::MOST_LINE_BYTES).unwrap()
        else {
            panic!()
        };
        layout
    }

    #[test]
    fn app_windows_layout_allows_parked_windows_and_nested_menus() {
        let mut layout = sample();
        let mut submenu = layout.cells[1].clone();
        submenu.parent = submenu.id.clone();
        submenu.id = "10".into();
        layout.cells.insert(0, submenu);
        prepare(&mut layout).unwrap();
        assert_eq!(layout.cells[1].exe, "notepad.exe");
        assert!(!layout.cells[3].title.contains('\n'));
        assert_eq!(layout.cells[4].cell, Default::default());
        layout.cells[2].parent = "10".into();
        assert!(prepare(&mut layout).is_err());
    }

    #[test]
    fn app_windows_layout_drops_only_the_unplaced_menu_and_its_children() {
        let mut layout = sample();
        let mut child = layout.cells[1].clone();
        child.parent = child.id.clone();
        child.id = "10".into();
        layout.cells.insert(0, child);
        for state in [State::Shown, State::Minimized, State::Covered] {
            let mut line = layout.clone();
            line.cells[1].state = state;
            if state == State::Shown {
                line.cells[2].cell = Default::default();
            }
            prepare(&mut line).unwrap();
            assert_eq!(line.cells.len(), 3);
            assert!(line.cells.iter().all(|c| !c.popup));
            assert_eq!(line.cells[0].state, state);
        }
        // A later snapshot can put both menus back.
        prepare(&mut layout).unwrap();
        assert_eq!(layout.cells.len(), 5);
    }

    #[test]
    fn app_windows_layout_counts_bad_menus_before_discarding_them() {
        let mut layout = sample();
        layout.cells[1].cell.w = 0;
        layout.cells[1].focus = true;
        assert!(prepare(&mut layout).is_err());
        layout.cells[1].focus = false;
        layout.cells[1].cell.w = i32::MAX;
        layout.cells[1].cell.h = i32::MAX;
        assert!(prepare(&mut layout).is_err());
        layout.cells[1].cell = Default::default();
        for id in 5..=MAX_WINDOWS + 1 {
            layout.cells.push(cells::Cell { id: id.to_string(), ..layout.cells[1].clone() });
        }
        assert!(prepare(&mut layout).is_err());
    }

    #[test]
    fn app_windows_layout_needs_unique_handles_and_one_focus() {
        for id in ["0", "01", "12a", "65814", ""] {
            let mut layout = sample();
            layout.cells[1].id = id.into();
            assert!(prepare(&mut layout).is_err());
        }
        let mut layout = sample();
        layout.cells[1].focus = true;
        assert!(prepare(&mut layout).is_err());
    }

    #[test]
    fn app_windows_layout_checks_pictures_and_input_frames_separately() {
        for value in [i32::MIN, -1, 0, i32::MAX] {
            let mut layout = sample();
            layout.cells[0].cell.w = value;
            assert!(prepare(&mut layout).is_err());
            let mut layout = sample();
            layout.cells[0].frame.h = value;
            assert!(prepare(&mut layout).is_err());
        }
        let mut layout = sample();
        layout.cells[0].frame.x = -20;
        prepare(&mut layout).unwrap();
        layout.cells[0].cell.x = i32::MAX;
        assert!(prepare(&mut layout).is_err());
        layout.cells[0].cell.x = 0;
        layout.cells[0].frame.x = i32::MIN;
        assert!(prepare(&mut layout).is_err());
    }

    #[test]
    fn app_windows_an_old_overflow_picture_stops_at_the_monitor_edge() {
        for (x, y) in [(40, 0), (0, 40)] {
            let mut layout = sample();
            layout.cells.truncate(1);
            let screen = layout.screen;
            let c = &mut layout.cells[0];
            c.overflow = true;
            c.frame = cells::Rect { x: 0, y: 0, w: screen.w, h: screen.h };
            c.cell = cells::Rect { x, y, ..c.frame };
            prepare(&mut layout).unwrap();
            let c = &layout.cells[0];
            assert_eq!(c.cell, cells::Rect { x, y, w: screen.w - x, h: screen.h - y });
            assert_eq!((c.frame.x, c.frame.y), (0, 0));
            layout.cells[0].cell.x = screen.w;
            assert!(prepare(&mut layout).is_err());
        }
    }

    #[test]
    fn app_windows_layout_flood_of_new_windows_ends_the_session() {
        use std::time::Duration;
        let mut first = sample().cells[0].clone();
        first.focus = false;
        first.cell.w = 100;
        let full = |pid: u32| Layout {
            cells: (1..=MAX_WINDOWS)
                .map(|i| cells::Cell { id: i.to_string(), pid, ..first.clone() })
                .collect(),
            ..sample()
        };
        let t = Instant::now();
        let mut model = cells::Model::new();
        let mut opened = Opened::new(t);
        // The same windows again and again open nothing.
        for _ in 0..1000 {
            opened.add(&model, &full(1), t).unwrap();
            model.layout(&full(1));
        }
        // Every line renumbers all of them.
        for pid in 2..=3 {
            opened.add(&model, &full(pid), t).unwrap();
            model.layout(&full(pid));
        }
        let flood = opened.add(&model, &full(4), t).unwrap_err();
        assert_eq!(flood.kind(), io::ErrorKind::QuotaExceeded);
        // A person opening a menu and a dialog every second never gets near it.
        let mut opened = Opened::new(t);
        for second in 0..600 {
            let mut layout = full(1);
            layout.cells.truncate(2);
            layout.cells[0].id = (1000 + second).to_string();
            layout.cells[1].id = (5000 + second).to_string();
            opened.add(&model, &layout, t + Duration::from_secs(second)).unwrap();
            model.layout(&layout);
        }
    }

    #[test]
    fn app_windows_layout_has_separate_count_and_picture_budgets() {
        let mut layout = sample();
        let mut first = layout.cells[0].clone();
        first.focus = false;
        layout.cells =
            (1..=MAX_WINDOWS).map(|i| cells::Cell { id: i.to_string(), ..first.clone() }).collect();
        prepare(&mut layout).unwrap();
        let mut large = Layout { screen: Size { w: 5120, h: 2880 }, ..layout.clone() };
        for c in &mut large.cells {
            c.cell = cells::Rect { x: 0, y: 0, w: 5120, h: 2880 };
            c.frame = c.cell;
        }
        large.cells.truncate(3);
        assert!(prepare(&mut large).is_err());
        large.cells.truncate(2);
        prepare(&mut large).unwrap();
        layout.cells.push(first);
        assert!(prepare(&mut layout).is_err());
    }
}
