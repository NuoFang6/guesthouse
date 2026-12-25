// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::{apply_wanted_result, osmose_drop_uses_desktop};
use crate::sizing::WantedScreen;
use guesthouse_window_cells_core::{Caption, Cell, Layout, Model, Point, Rect, Size, State};

fn cell(id: &str, cls: &str, focus: bool) -> Cell {
    Cell {
        id: id.into(),
        pid: 1,
        exe: "app.exe".into(),
        app: String::new(),
        name: String::new(),
        cls: cls.into(),
        title: String::new(),
        cell: Rect { x: 0, y: 0, w: 400, h: 300 },
        frame: Rect { x: 0, y: 0, w: 400, h: 300 },
        popup: false,
        parent: String::new(),
        owner: String::new(),
        rel: Point { x: 0, y: 0 },
        state: State::Shown,
        overflow: false,
        focus,
        caption: Caption::default(),
        resizable: true,
        corner: 0,
        maximized: 0,
    }
}

#[test]
fn osmose_drop_targets_desktop_only_for_non_explorer_windows() {
    let prepare = |cells: Vec<Cell>| {
        let mut layout = Layout { seq: 1, screen: Size { w: 1920, h: 1080 }, cells };
        let explorers = super::super::apps::layout::prepare(&mut layout).unwrap();
        assert!(layout.cells.iter().all(|c| c.cls.is_empty()));
        let mut model = Model::new();
        model.layout(&layout);
        (model, explorers)
    };
    let (explorer, explorer_ids) = prepare(vec![cell("1", "CabinetWClass", true)]);
    let (legacy_explorer, legacy_ids) = prepare(vec![cell("2", "ExploreWClass", true)]);
    let (notepad, notepad_ids) = prepare(vec![cell("3", "Notepad", true)]);
    let (unfocused, unfocused_ids) = prepare(vec![cell("4", "Notepad", false)]);
    assert!(!osmose_drop_uses_desktop(false, false, notepad.cells(), &notepad_ids));
    assert!(!osmose_drop_uses_desktop(true, true, notepad.cells(), &notepad_ids));
    assert!(!osmose_drop_uses_desktop(true, false, explorer.cells(), &explorer_ids));
    assert!(!osmose_drop_uses_desktop(true, false, legacy_explorer.cells(), &legacy_ids));
    assert!(!osmose_drop_uses_desktop(true, false, unfocused.cells(), &unfocused_ids));
    assert!(osmose_drop_uses_desktop(true, false, notepad.cells(), &notepad_ids));
}

#[test]
fn stale_wanted_result_does_not_overwrite_newer_success() {
    let wanted_a = WantedScreen::wanted(1280.0, 720.0, true, 60);
    let wanted_b = WantedScreen::wanted(1440.0, 900.0, true, 120);
    let mut last = Some(wanted_b.clone());

    // Late failure for A must not match or clear B.
    assert!(!apply_wanted_result(&mut last, &wanted_a, true));
    assert_eq!(last.as_ref(), Some(&wanted_b));

    // Failure for current B matches and clears last.
    assert!(apply_wanted_result(&mut last, &wanted_b, true));
    assert_eq!(last, None);
}
