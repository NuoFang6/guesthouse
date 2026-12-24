//! Tests of what has no Windows in it: the messages, the JSON and XML read, the cells' order and
//! placement, the screen a layout needs, popups' margins, and the proof on a loopback connection.

use super::apps::{
    app_id, app_json, combine, is_minor, logo_score, manifest_display_name, manifest_logos,
    ordinal_ignore_case,
};
use super::display::{display_line, need_of, offered_from};
use super::json::{Value, num, parse_object, text};
use super::link::{
    Lines, answer_caller, answer_line, answer_with_target_line, cell_json, hello_line, js, layout_cells,
    layout_focus, state_of, still,
};
use super::native::{Hwnd, Rect, WS_THICKFRAME};
use super::place::{hit, packs_into};
use super::popups::{edge_margin, is_blank, lum, margins_of, reads_light};
use super::state::*;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize};
use std::sync::{Arc, Mutex};

mod connection;

#[test]
fn a_trackpads_turn_keeps_its_size_and_direction() {
    use super::wheel::turns;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOUSEEVENTF_HWHEEL, MOUSEEVENTF_WHEEL};
    assert_eq!(turns(-7, 0), Some(vec![(MOUSEEVENTF_WHEEL, -7)]));
    assert_eq!(turns(3, 2), Some(vec![(MOUSEEVENTF_WHEEL, 3), (MOUSEEVENTF_HWHEEL, -2)]));
    assert_eq!(turns(0, 0), Some(vec![]));
    assert_eq!(turns(6001, 0), None);
    assert_eq!(turns(0, i64::MIN + 1), None);
}

fn quoted(s: &str) -> String {
    let mut out = String::new();
    js(&mut out, s);
    out
}

fn helper() -> Helper {
    let shared = Arc::new(Shared {
        key: "k".repeat(64),
        links: Mutex::new(Links::default()),
        host_maximizes: AtomicBool::new(false),
        unauthenticated: AtomicI32::new(0),
        window: AtomicIsize::new(0),
        jobs: Mutex::new(None),
    });
    let mut helper = Helper::new(shared, "0".repeat(32), 1);
    helper.ov_w = 1000;
    helper.ov_h = 800;
    helper.pack_r = 1000;
    helper.pack_b = 760;
    helper
}

fn cell(src: Hwnd, w: i32, h: i32) -> Cell {
    Cell {
        src,
        active: true,
        frame: Rect { l: 0, t: 0, r: w, b: h },
        cell_w: w,
        cell_h: h,
        src_w: w,
        src_h: h,
        ..Cell::default()
    }
}

// ================================================================ JSON
#[test]
fn json_reads_as_javascript_serializer() {
    let r =
        parse_object(r#"{"t":"resize","n":7,"id":"123","w":640.5,"h":481.5,"icons":false,"x":"a\"b\u0041"}"#)
            .unwrap();
    assert_eq!(text(&r, "t"), "resize");
    assert_eq!(num(&r, "n", -1), 7);
    // ties to even, as Convert.ToInt64
    assert_eq!(num(&r, "w", 0), 640);
    assert_eq!(num(&r, "h", 0), 482);
    assert_eq!(text(&r, "icons"), "False");
    assert_eq!(text(&r, "x"), "a\"bA");
    assert_eq!(text(&r, "missing"), "");
    assert_eq!(num(&r, "missing", 64), 64);
    // a number as text is read, text that is no number takes the fallback
    let r = parse_object(r#"{"n":"12","m":"twelve"}"#).unwrap();
    assert_eq!(num(&r, "n", -1), 12);
    assert_eq!(num(&r, "m", -1), -1);
}

#[test]
fn json_refuses_what_is_no_object() {
    assert!(parse_object("[1,2]").is_none());
    assert!(parse_object("{\"a\":").is_none());
    assert!(parse_object("nonsense").is_none());
    assert!(parse_object("{\"a\":1} x").is_none());
    assert!(matches!(parse_object("{\"a\":{\"b\":[1,{}]}}"), Some(Value::Object(_))));
}

#[test]
fn json_has_a_depth_limit() {
    let deep = format!("{{\"a\":{}1{}}}", "[".repeat(200), "]".repeat(200));
    assert!(parse_object(&deep).is_none());
}

// ================================================================ Messages
#[test]
fn strings_are_escaped_as_the_csharp_did() {
    assert_eq!(quoted("a\"b\\c\nd\re\tf"), r#""a\"b\\c\nd\re\tf""#);
    assert_eq!(quoted("\u{1}\u{1f}"), r#""\u0001\u001f""#);
    assert_eq!(quoted("é/<>"), "\"é/<>\"");
}

#[test]
fn hello_answer_and_display_lines() {
    assert_eq!(
        hello_line("ab", 1920, 1080, 150),
        r#"{"t":"hello","v":1,"session":"ab","screen":{"w":1920,"h":1080},"scale":150}"#
    );
    assert_eq!(answer_line(3, true, "ignored"), r#"{"t":"answer","re":3,"ok":true}"#);
    assert_eq!(
        answer_with_target_line(3, true, "ignored", Some(42)),
        r#"{"t":"answer","re":3,"ok":true,"target":"42"}"#
    );
    assert_eq!(
        answer_with_target_line(3, false, "denied", Some(42)),
        r#"{"t":"answer","re":3,"ok":false,"error":"denied"}"#
    );
    assert_eq!(
        answer_line(-1, false, "no \"window\""),
        r#"{"t":"answer","re":-1,"ok":false,"error":"no \"window\""}"#
    );
    assert_eq!(
        display_line(125, &[100, 125, 150], None),
        r#"{"t":"display","scale":125,"steps":[100,125,150]}"#
    );
    assert_eq!(
        display_line(100, &[], Some((2000, 1200))),
        r#"{"t":"display","scale":100,"steps":[],"need":{"w":2000,"h":1200}}"#
    );
    assert_eq!(super::form::desktop_line("secure"), r#"{"t":"desktop","kind":"secure"}"#);
}

#[test]
fn a_cell_in_the_layout() {
    let mut c = cell(42, 300, 200);
    c.pid = 9;
    c.exe = "notepad.exe".into();
    c.app = r"C:\Windows\notepad.exe".into();
    c.name = "Notepad".into();
    c.cls = "Notepad".into();
    c.title = "a \"b\"".into();
    c.placed = true;
    c.x = 10;
    c.y = 20;
    c.frame = Rect { l: 100, t: 50, r: 400, b: 250 };
    c.style = WS_THICKFRAME;
    c.fg = true;
    c.caption_h = 31;
    c.buttons_w = 138;
    c.owner_cell = 7;
    c.maximized = 2;
    let mut out = String::new();
    cell_json(&mut out, &c, 1, 2, 8, Some(42));
    assert_eq!(
        out,
        concat!(
            r#"{"id":"42","pid":9,"exe":"notepad.exe","app":"C:\\Windows\\notepad.exe","name":"Notepad","cls":"Notepad","#,
            r#""title":"a \"b\"","cell":{"x":11,"y":22,"w":300,"h":200},"frame":{"x":100,"y":50,"w":300,"h":200},"#,
            r#""popup":false,"parent":"","owner":"7","rel":{"x":0,"y":0},"state":"shown","overflow":false,"focus":true,"#,
            r#""caption":{"h":31,"buttons_w":138},"resizable":true,"corner":8,"maximized":2}"#
        )
    );
}

#[test]
fn a_cell_not_placed_has_no_size() {
    let c = cell(5, 300, 200);
    let mut out = String::new();
    cell_json(&mut out, &c, 1, 2, 0, None);
    assert!(out.contains(r#""cell":{"x":0,"y":0,"w":0,"h":0}"#), "{out}");
    assert!(out.contains(r#""state":"covered""#), "{out}");
}

#[test]
fn the_state_of_a_cell() {
    let mut c = cell(1, 10, 10);
    assert_eq!(state_of(&c), "covered");
    c.placed = true;
    assert_eq!(state_of(&c), "shown");
    c.hidden = true;
    assert_eq!(state_of(&c), "covered");
    c.iconic = true;
    assert_eq!(state_of(&c), "minimized");
    let mut popup = cell(2, 10, 10);
    popup.popup = true;
    assert_eq!(state_of(&popup), "covered");
}

// ================================================================ What the layout tells
#[test]
fn a_new_size_is_told_once_it_stood() {
    let mut c = cell(1, 300, 200);
    c.born_at = 1000;
    assert!(!still(&mut c, 1000, 1000, 800));
    assert!(!still(&mut c, 1000 + NEW_SIZE_STILL_MS_FOR_TEST - 1, 1000, 800));
    assert!(still(&mut c, 1000 + NEW_SIZE_STILL_MS_FOR_TEST, 1000, 800));
    // once told, always
    c.src_w = 900;
    assert!(still(&mut c, 1000 + NEW_SIZE_STILL_MS_FOR_TEST, 1000, 800));
}

#[test]
fn a_cell_not_whole_waits_at_most_the_limit() {
    let mut c = cell(1, 300, 200);
    c.born_at = 0;
    c.cell_w = 100;
    assert!(!still(&mut c, 1000, 1000, 800));
    assert!(still(&mut c, super::link::NEW_SIZE_MOST_MS, 1000, 800));
}

const NEW_SIZE_STILL_MS_FOR_TEST: i64 = super::link::NEW_SIZE_STILL_MS;

#[test]
fn the_mac_can_fit_a_newcomer_while_linux_grows_the_screen() {
    use super::work::first_check;
    for grows in [false, true] {
        let mut helper = helper();
        helper.screen_grows = grows;
        helper.cells.insert(cell(1, 800, 500));
        let mut new = cell(2, 800, 500);
        new.born_at = 5000;
        new.in_done = true;
        new.id_settled = true;
        new.fg = true;
        new.frame = Rect { l: 50, t: 60, r: 850, b: 560 };
        helper.cells.insert(new);
        helper.place_all(5000, &[]);
        assert!(layout_cells(&mut helper.cells, 5000, 1000, 800, grows).is_empty());
        assert_eq!(first_check(&helper.cells[2], 5000, grows, &[]), Some(if grows { 3000 } else { 200 }));
        let list = layout_cells(&mut helper.cells, 5200, 1000, 800, grows);
        if grows {
            assert!(list.is_empty());
            assert_eq!(first_check(&helper.cells[2], 5200, grows, &[]), Some(2800));
            helper.place_all(7999, &[]);
            assert!(!helper.cells[2].placed);
            helper.place_all(8000, &[]);
        } else {
            assert_eq!(list, [2]);
            assert_eq!(state_of(&helper.cells[2]), "covered");
            assert_eq!(state_of(&helper.cells[1]), "shown");
            assert_eq!(first_check(&helper.cells[2], 5200, grows, &[]), Some(DEBOUNCE_MS));
            helper.place_all(5200 + DEBOUNCE_MS, &[]);
        }
        helper.update_hidden();
        assert_eq!(state_of(&helper.cells[2]), "shown");
        assert_eq!(first_check(&helper.cells[2], 8000, grows, &[]), None);
    }
}

#[test]
fn a_newcomer_waits_only_for_its_own_resize_and_only_while_it_needs_room() {
    use super::work::first_check;
    let newcomer = || {
        let mut helper = helper();
        helper.screen_grows = false;
        helper.cells.insert(cell(1, 800, 500));
        let mut new = cell(2, 800, 500);
        new.in_done = true;
        new.id_settled = true;
        new.fg = true;
        new.style = WS_THICKFRAME;
        helper.cells.insert(new);
        helper.place_all(5000, &[]);
        assert_eq!(layout_cells(&mut helper.cells, 5000, 1000, 800, false), [2]);
        // A work pass can come before the Mac has replied.
        helper.place_all(5001, &[]);
        assert!(!helper.cells[2].placed);
        helper
    };
    let mut other = newcomer();
    other.held_back = true;
    other.place_all(5030, &[1]);
    assert!(!other.cells[2].placed);
    other.layout_released(5030);
    other.place_all(5031, &[1]);
    assert!(!other.cells[2].placed);
    other.place_all(5060, &[1]);
    other.update_hidden();
    assert!(other.cells[2].overflow && other.cells[2].shown());

    let mut fits = newcomer();
    fits.place_all(5030, &[2]);
    fits.update_hidden();
    assert!(fits.cells[1].shown() && !fits.cells[2].placed);
    assert_eq!(first_check(&fits.cells[2], 5030, false, &[2]), Some(470));
    fits.cells[2].src_w = 180;
    fits.size_cell(2, 5100);
    fits.place_all(5100, &[2]);
    fits.update_hidden();
    assert!(fits.cells[1].shown() && fits.cells[2].shown());
    assert!(!fits.cells[2].overflow);
    assert_eq!(first_check(&fits.cells[2], 5100, false, &[2]), None);

    let mut stuck = newcomer();
    assert_eq!(layout_cells(&mut stuck.cells, 5100, 1000, 800, false), [2]);
    stuck.place_all(5499, &[2]);
    assert!(!stuck.cells[2].placed);
    stuck.place_all(5500, &[2]);
    stuck.update_hidden();
    assert!(stuck.cells[2].overflow && stuck.cells[2].shown());
}

#[test]
fn no_stability_timer_until_the_first_size_or_after_it_settled() {
    use super::work::first_check;
    let mut c = cell(1, 300, 200);
    c.born_at = 5000;
    c.ever_placed = true;
    c.in_done = true;
    assert_eq!(first_check(&c, 5000, false, &[]), None);
    c.id_settled = true;
    assert_eq!(first_check(&c, 5000, false, &[]), None);
    c.cell_w = 250;
    assert!(!still(&mut c, 5000, 1000, 800));
    assert_eq!(first_check(&c, 5200, false, &[]), Some(1300));
    assert_eq!(first_check(&c, 6500, false, &[]), None);
}

#[test]
fn the_layout_takes_popups_only_with_their_windows() {
    let mut cells = Cells::default();
    let mut window = cell(10, 300, 200);
    window.in_done = true;
    window.id_settled = true;
    window.ever_placed = true;
    window.placed = true;
    window.told_at = Some(0);
    window.order = 2;
    let mut popup = cell(11, 50, 50);
    popup.popup = true;
    popup.in_done = true;
    popup.id_settled = true;
    popup.placed = true;
    popup.parent = 10;
    popup.order = 3;
    let mut popup_of_popup = popup.clone();
    popup_of_popup.src = 12;
    popup_of_popup.parent = 11;
    popup_of_popup.order = 1;
    let mut stray = popup.clone();
    stray.src = 13;
    stray.parent = 99;
    let mut stray_child = popup.clone();
    stray_child.src = 14;
    stray_child.parent = 13;
    for c in [stray_child, popup_of_popup, window, popup, stray] {
        cells.insert(c);
    }
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800, true), vec![12, 10, 11]);
    cells[10].hidden = true;
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800, true), [10]);
    cells[10].hidden = false;
    cells[11].placed = false;
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800, true), [10]);
    cells[11].placed = true;
    cells[11].parent = 12;
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800, true), [10]);
    cells[11].parent = 10;
    cells[11].frame = Rect { l: 1000, t: 0, r: 1050, b: 50 };
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800, false), [10]);
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800, true), [12, 10, 11]);
    // the window goes, and its popups with it
    cells[10].active = false;
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800, true), Vec::<Hwnd>::new());
}

#[test]
fn a_window_that_was_a_popup_does_not_wait_for_menu_margins() {
    let mut helper = helper();
    let mut c = cell(7, 400, 300);
    c.pid = 42;
    c.id_settled = true;
    c.has_orig = true;
    c.orig_l = 555;
    c.start_role(true, 100, 1000, 800);
    assert!(!c.in_done);
    c.on_site = true;
    c.placed = true;
    c.in_l = 7;
    c.have_cand = true;
    c.in_tries = 4;
    c.pre_until = 500;
    c.start_role(false, 130, 1000, 800);
    assert!(c.in_done && !c.on_site && !c.placed && !c.have_cand);
    assert_eq!((c.in_l, c.in_tries, c.pre_until), (0, 0, 0));
    assert_eq!(c.picture_size(), (400, 300));
    helper.cells.insert(c);
    helper.place_all(130, &[]);
    assert!(layout_cells(&mut helper.cells, 130, 1000, 800, true).is_empty());
    assert_eq!(layout_cells(&mut helper.cells, 330, 1000, 800, true), [7]);
    let c = &mut helper.cells[7];
    c.caption_h = 36;
    c.move_at = 430;
    c.start_role(true, 400, 1000, 800);
    assert!(!c.in_done && c.told_at.is_none() && !c.ever_placed && !c.placed);
    assert_eq!((c.caption_h, c.move_at, c.in_at), (0, 0, 400 + INSET_FIRST_MS));
    assert!(c.has_orig && c.id_settled);
    assert_eq!((c.pid, c.orig_l), (42, 555));
    assert!(layout_cells(&mut helper.cells, 650, 1000, 800, true).is_empty());
}

#[test]
fn a_frame_host_that_changes_role_on_wake_is_identified_once() {
    let mut c = cell(7, 400, 300);
    c.popup = true;
    c.id_settled = true;
    c.id_state.settled = true;
    c.dormant_at = 100;
    c.start_role(false, 130, 1000, 800);
    assert!(c.id_state.should_identify(true, c.dormant_at, 130));
    assert!(!c.id_state.should_identify(true, c.dormant_at, 150));
    c.start_role(true, 180, 1000, 800);
    assert!(!c.id_state.should_identify(true, c.dormant_at, 180));
}

#[test]
fn a_measured_menu_that_loses_its_spot_can_come_back() {
    let mut helper = helper();
    helper.ov_w = 1100;
    helper.pack_r = 1100;
    let mut parent = cell(1, 800, 760);
    parent.frame = Rect { l: 0, t: 0, r: 800, b: 760 };
    parent.in_done = true;
    parent.id_settled = true;
    parent.told_at = Some(0);
    helper.cells.insert(parent);
    let mut menu = cell(2, 200, 200);
    menu.frame = Rect { l: 800, t: 0, r: 1000, b: 200 };
    menu.popup = true;
    menu.owner = 1;
    menu.in_done = true;
    menu.id_settled = true;
    helper.cells.insert(menu);
    for (width, ids) in [(1100, vec![1, 2]), (1000, vec![1]), (1100, vec![1, 2])] {
        helper.pack_r = width;
        helper.cells[2].placed = false;
        helper.place_all(100, &[]);
        helper.compute_parents();
        assert_eq!(layout_cells(&mut helper.cells, 100, 1100, 800, false), ids);
    }
}

#[test]
fn the_menu_and_its_picture_follow_the_dialog_and_subtract_both_margins() {
    let mut helper = helper();
    for (h, x, width) in [(1, 0, 450), (2, 452, 450), (3, 472, 120), (4, 500, 60)] {
        let mut c = cell(h, width, if h < 3 { 400 } else { 100 });
        c.frame = Rect { l: x, t: 0, r: x + width, b: c.cell_h };
        c.owner = h - 1;
        c.popup = h >= 3;
        c.in_done = true;
        c.order = h as i32;
        helper.cells.insert(c);
    }
    helper.cells[3].in_l = 5;
    helper.cells[3].in_t = 3;
    helper.cells[4].in_l = 2;
    helper.place_all(100, &[]);
    helper.compute_parents();
    let menu = &helper.cells[3];
    assert!(menu.on_site);
    assert_eq!((menu.site_under, menu.parent, menu.rel_x), (2, 2, 25));
    let sub = &helper.cells[4];
    assert_eq!((sub.parent, sub.rel_x, sub.rel_y), (3, 25, -3));
}

// ================================================================ The cells' order
#[test]
fn cells_enumerate_as_a_dictionary_does() {
    let mut cells = Cells::default();
    for h in [1, 2, 3, 4] {
        cells.insert(cell(h, 1, 1));
    }
    cells.remove(2);
    cells.remove(4);
    // the last removed place is taken first
    cells.insert(cell(5, 1, 1));
    cells.insert(cell(6, 1, 1));
    cells.insert(cell(7, 1, 1));
    assert_eq!(cells.keys(), vec![1, 6, 3, 5, 7]);
    assert!(cells.contains(6) && !cells.contains(2));
    // inserting a cell that is there replaces it in its place
    let mut again = cell(3, 9, 9);
    again.x = 77;
    cells.insert(again);
    assert_eq!(cells.keys(), vec![1, 6, 3, 5, 7]);
    assert_eq!(cells[3].x, 77);
}

// ================================================================ Placement
#[test]
fn rectangles_hit() {
    assert!(hit((0, 0, 10, 10), (9, 9, 10, 10)));
    assert!(!hit((0, 0, 10, 10), (10, 0, 10, 10)));
    assert!(!hit((0, 0, 10, 10), (0, 10, 10, 10)));
}

#[test]
fn boxes_pack_corner_to_corner() {
    assert!(packs_into(&[(500, 400), (498, 400)], 1000, 400));
    assert!(!packs_into(&[(500, 400), (499, 400)], 1000, 400));
    // the second goes below the first
    assert!(packs_into(&[(600, 300), (600, 300)], 600, 602));
    assert!(!packs_into(&[(600, 300), (600, 300)], 600, 601));
    assert!(packs_into(&[], 0, 0));
}

#[test]
fn a_cell_takes_the_first_free_spot() {
    let mut helper = helper();
    let mut a = cell(1, 400, 300);
    a.placed = true;
    helper.cells.insert(a);
    helper.cells.insert(cell(2, 400, 300));
    assert!(helper.try_spot(2));
    assert_eq!((helper.cells[2].x, helper.cells[2].y), (400 + CELL_GAP, 0));
    // one too wide for the rest of the row goes below
    helper.cells.insert(cell(3, 300, 300));
    assert!(helper.try_spot(3));
    assert_eq!((helper.cells[3].x, helper.cells[3].y), (0, 300 + CELL_GAP));
    // and one that fits nowhere finds no spot
    helper.cells.insert(cell(4, 900, 700));
    assert!(!helper.try_spot(4));
    assert!(!helper.cells[4].placed);
}

#[test]
fn overflow_and_closed_menus_take_no_space() {
    let mut helper = helper();
    let mut over = cell(1, 1000, 760);
    over.placed = true;
    over.overflow = true;
    helper.cells.insert(over);
    let mut menu = cell(2, 1000, 760);
    menu.placed = true;
    menu.popup = true;
    menu.active = false;
    helper.cells.insert(menu);
    assert!(!helper.collides(3, false, 0, 0, 100, 100));
    // an overflow cell is in a popup's way
    assert!(helper.collides(3, true, 0, 0, 100, 100));
}

#[test]
fn either_fixed_window_can_come_to_the_front() {
    let mut helper = helper();
    for h in 1..=2 {
        let mut c = cell(h, 800, 500);
        c.ever_placed = true;
        c.stamp = h as i32;
        helper.cells.insert(c);
    }
    helper.cells.insert(cell(3, 150, 100));
    helper.place_all(0, &[]);
    assert!(helper.cells[2].overflow);
    helper.cells[2].fg = true;
    helper.cells[1].stamp = 3;
    helper.update_hidden();
    // Until Windows grants the focus, a click would still hit the second window.
    assert!(helper.cells[1].hidden);
    for front in [1, 2, 1] {
        helper.cells[1].fg = front == 1;
        helper.cells[2].fg = front == 2;
        helper.update_hidden();
        assert_eq!(state_of(&helper.cells[front]), "shown");
        assert_eq!(state_of(&helper.cells[3 - front]), "covered");
        assert_eq!(state_of(&helper.cells[3]), "shown");
    }
}

#[test]
fn minimizing_either_window_frees_its_spot_and_hides_its_picture() {
    for minimized in [1, 2] {
        let mut helper = helper();
        for h in 1..=2 {
            let mut c = cell(h, 800, 500);
            c.ever_placed = true;
            c.fg = h == 2;
            helper.cells.insert(c);
        }
        helper.place_all(0, &[]);
        helper.update_hidden();
        helper.cells[minimized].thumb_dirty = false;
        helper.cells[minimized].iconic = true;
        helper.place_all(0, &[]);
        helper.update_hidden();
        let c = &helper.cells[minimized];
        assert_eq!(state_of(c), "minimized");
        assert!(c.thumb_dirty && !c.placed && !c.overflow);
        let other = &helper.cells[3 - minimized];
        assert_eq!(state_of(other), "shown");
        assert!(!other.overflow);
        helper.cells[minimized].iconic = false;
        helper.cells[minimized].fg = true;
        helper.cells[3 - minimized].fg = false;
        helper.place_all(0, &[]);
        helper.update_hidden();
        assert_eq!(state_of(&helper.cells[minimized]), "shown");
    }
}

#[test]
fn a_full_screen_player_can_be_an_owned_window_but_a_menu_stays_a_menu() {
    use super::native::{WS_CAPTION, WS_EX_NOACTIVATE, WS_POPUP};
    use super::scan::{fills_monitor, window_role};
    let screen = Rect { l: 0, t: 0, r: 1000, b: 800 };
    assert!(fills_monitor(screen, 1000, 800));
    assert!(!fills_monitor(Rect { l: 40, ..screen }, 1000, 800));
    assert!(!fills_monitor(Rect { b: 760, ..screen }, 1000, 800));
    assert_eq!(window_role(WS_POPUP, 0, false, true, true), (false, true));
    assert_eq!(window_role(WS_THICKFRAME, 0, false, false, true), (false, true));
    assert_eq!(window_role(WS_CAPTION, 0, false, false, true), (false, false));
    assert_eq!(window_role(WS_POPUP, 0, false, true, false), (true, false));
    assert_eq!(window_role(WS_POPUP, 0, true, true, true), (true, false));
    assert_eq!(window_role(WS_POPUP, WS_EX_NOACTIVATE, false, true, true), (true, false));
}

#[test]
fn full_screen_takes_the_monitor_and_gives_the_other_windows_back() {
    for (l, t, b) in [(40, 0, 800), (0, 40, 800), (0, 0, 760), (0, 0, 800)] {
        let mut helper = helper();
        helper.screen_grows = false;
        helper.pack_l = l;
        helper.pack_t = t;
        helper.pack_b = b;
        for h in 1..=2 {
            let mut c = cell(h, 400, 300);
            c.order = h as i32;
            c.in_done = true;
            c.id_settled = true;
            c.told_at = Some(0);
            helper.cells.insert(c);
        }
        helper.place_all(100, &[]);
        let old = (helper.cells[1].x, helper.cells[1].y);
        let c = &mut helper.cells[2];
        c.start_role(false, 200, 1000, 800);
        c.full_screen = true;
        c.fg = true;
        c.style = WS_THICKFRAME;
        c.src_w = 1000;
        c.src_h = 800;
        c.frame = Rect { l: 0, t: 0, r: 1000, b: 800 };
        let mut menu = cell(3, 60, 50);
        menu.popup = true;
        menu.owner = 1;
        menu.in_done = true;
        menu.id_settled = true;
        helper.cells.insert(menu);
        helper.place_all(200, &[]);
        helper.update_hidden();
        helper.compute_parents();
        assert_eq!(layout_cells(&mut helper.cells, 200, 1000, 800, false), [1, 2]);
        assert_eq!(helper.cells.values().filter(|c| c.shown()).count(), 1);
        assert_eq!(state_of(&helper.cells[1]), "covered");
        let mut json = String::new();
        cell_json(&mut json, &helper.cells[2], 0, 0, 0, layout_focus(&helper.cells));
        assert!(json.contains(r#""focus":true"#));
        assert!(json.contains(r#""cell":{"x":0,"y":0,"w":1000,"h":800}"#));
        assert!(json.contains(r#""frame":{"x":0,"y":0,"w":1000,"h":800}"#));
        assert!(json.contains(r#""resizable":false"#));
        // A Dock selection can leave the player running in the background.
        helper.cells[1].fg = true;
        helper.cells[2].fg = false;
        helper.update_hidden();
        assert!(helper.cells[1].shown() && !helper.cells[2].shown());
        helper.cells[1].fg = false;
        helper.cells[2].fg = true;
        helper.update_hidden();
        assert!(helper.cells[2].shown());
        // F11 or Escape returns the same window to ordinary packing.
        let c = &mut helper.cells[2];
        c.src_w = 400;
        c.src_h = 300;
        c.start_role(false, 300, 1000, 800);
        helper.place_all(300, &[]);
        helper.update_hidden();
        assert!(helper.cells[1].shown() && helper.cells[2].shown());
        assert_eq!((helper.cells[1].x, helper.cells[1].y), old);
        assert!(helper.cells[2].x >= l && helper.cells[2].y >= t);
    }
}

#[test]
fn an_oversized_window_still_stops_at_the_work_area_edge() {
    let mut helper = helper();
    helper.screen_grows = false;
    helper.pack_l = 40;
    helper.pack_t = 25;
    let mut c = cell(1, 1000, 800);
    c.ever_placed = true;
    helper.cells.insert(c);
    helper.place_all(200, &[]);
    let c = &helper.cells[1];
    assert_eq!((c.x, c.y, c.picture_size()), (40, 25, (960, 735)));
}

#[test]
fn closing_an_owned_full_screen_video_reveals_its_player() {
    let mut helper = helper();
    helper.screen_grows = false;
    let mut owner = cell(1, 600, 400);
    owner.fg = true;
    owner.z = 2;
    helper.cells.insert(owner);
    let mut video = cell(2, 1000, 800);
    video.full_screen = true;
    video.owner = 1;
    video.z = 1;
    video.id_settled = true;
    helper.cells.insert(video);
    helper.place_all(100, &[]);
    helper.update_hidden();
    helper.compute_parents();
    assert!(helper.cells[2].shown() && !helper.cells[1].shown());
    assert_eq!(helper.cells[2].owner_cell, 0);
    let focus = layout_focus(&helper.cells);
    assert_eq!(focus, Some(2));
    let mut json = String::new();
    cell_json(&mut json, &helper.cells[1], 0, 0, 0, focus);
    assert!(json.contains(r#""focus":false"#));
    json.clear();
    cell_json(&mut json, &helper.cells[2], 0, 0, 0, focus);
    assert!(json.contains(r#""focus":true"#));
    // A blur keeps the picture but must no longer accept keys.
    helper.cells[2].told_at = Some(100);
    helper.cells[1].fg = false;
    helper.update_hidden();
    assert!(helper.cells[2].shown());
    assert_eq!(layout_focus(&helper.cells), None);
    helper.cells[1].fg = true;
    helper.cells.remove(2);
    helper.place_all(150, &[]);
    helper.update_hidden();
    assert!(helper.cells[1].shown());
    assert_eq!(layout_focus(&helper.cells), Some(1));
}

#[test]
fn a_settled_resize_keeps_its_place_when_it_fits() {
    let mut helper = helper();
    let mut a = cell(1, 400, 300);
    a.placed = true;
    a.move_at = 5;
    a.src_w = 450;
    helper.cells.insert(a);
    let mut b = cell(2, 400, 300);
    b.placed = true;
    b.x = 600;
    helper.cells.insert(b);
    helper.settle(10);
    assert!(helper.cells[1].placed);
    assert_eq!(helper.cells[1].cell_w, 450);
    // grown into its neighbour, it gives its place up
    helper.cells[1].move_at = 5;
    helper.cells[1].src_w = 700;
    helper.settle(10);
    assert!(!helper.cells[1].placed);
    assert_eq!(helper.cells[1].cell_w, 700);
}

#[test]
fn a_host_resize_uses_the_last_source_size_even_when_windows_refuses_it() {
    let mut helper = helper();
    let mut a = cell(1, 400, 300);
    a.placed = true;
    helper.cells.insert(a);
    let mut b = cell(2, 400, 300);
    b.placed = true;
    b.x = 600;
    helper.cells.insert(b);
    helper.cells[1].src_w = 700;
    helper.size_cell(1, 100);
    helper.settle(100 + SETTLE_MS);
    assert!(!helper.cells[1].placed);
    helper.cells.remove(2);
    helper.place_all(600, &[]);
    helper.cells[1].src_w = 800;
    helper.size_cell(1, 700);
    helper.cells[1].move_at = 801;
    helper.settle(810);
    assert_eq!(helper.cells[1].picture_size(), (800, 300));
    // Another change between losing a spot and being placed again.
    helper.cells[1].placed = false;
    helper.cells[1].move_at = 900;
    helper.cells[1].src_w = 850;
    helper.size_cell(1, 850);
    helper.place_all(870, &[]);
    helper.settle(900);
    assert_eq!(helper.cells[1].picture_size(), (850, 300));
    assert_eq!(helper.cells[1].move_at, 0);
}

#[test]
fn only_a_wholly_off_screen_frame_waits_for_parking() {
    let mut helper = helper();
    let mut a = cell(1, 400, 300);
    a.placed = true;
    a.frame = Rect { l: -400, t: 0, r: 0, b: 300 };
    a.note_park(100, true);
    helper.cells.insert(a);
    helper.update_hidden();
    assert_eq!(state_of(&helper.cells[1]), "covered");
    helper.cells[1].frame = Rect { l: 0, t: -5, r: 400, b: 295 };
    helper.cells[1].thumb_dirty = false;
    let mut menu = cell(2, 100, 100);
    menu.popup = true;
    menu.placed = true;
    menu.x = 500;
    menu.frame = Rect { l: -5, t: 30, r: 95, b: 130 };
    helper.cells.insert(menu);
    helper.update_hidden();
    assert!(helper.cells[1].thumb_dirty);
    assert_eq!(state_of(&helper.cells[1]), "shown");
    assert_eq!(state_of(&helper.cells[2]), "shown");
}

#[test]
fn a_posted_move_gets_one_check_and_a_settled_window_none() {
    let mut c = cell(1, 400, 300);
    assert!(!c.take_park_check(100));
    c.note_park(100, true);
    assert!(!c.take_park_check(100 + PARK_SETTLE_MS - 1));
    assert!(c.take_park_check(100 + PARK_SETTLE_MS));
    assert!(!c.take_park_check(100 + PARK_SETTLE_MS + 1));
    c.note_park(500, false);
    assert!(!c.take_park_check(500 + PARK_BACKOFF_MS));
}

#[test]
fn moving_or_refusing_to_move_does_not_close_either_host_window() {
    for grows in [false, true] {
        let mut helper = helper();
        helper.screen_grows = grows;
        helper.cells.insert(cell(1, 400, 300));
        let mut new = cell(2, 400, 300);
        new.fg = true;
        new.frame = Rect { l: 50, t: 0, r: 450, b: 300 };
        new.win = new.frame;
        helper.cells.insert(new);
        helper.place_all(100, &[]);
        assert_eq!(helper.cells[2].x, 400 + CELL_GAP);
        for sent in [false, true] {
            let c = &mut helper.cells[2];
            c.note_park(100, sent);
            assert_eq!(c.park_after, 100 + if sent { PARK_SETTLE_MS } else { PARK_BACKOFF_MS });
            assert_eq!(c.has_orig, sent);
            helper.update_hidden();
            assert!(helper.cells[1].shown() && helper.cells[2].shown());
            let mut out = String::new();
            cell_json(&mut out, &helper.cells[2], 0, 0, 0, layout_focus(&helper.cells));
            assert!(out.contains(r#""frame":{"x":50,"y":0,"w":400,"h":300}"#));
        }
    }
}

#[test]
fn an_overflow_window_must_reach_the_screen_to_cover_another() {
    for grows in [false, true] {
        let mut helper = helper();
        helper.screen_grows = grows;
        helper.pack_l = 40;
        helper.cells.insert(cell(1, 400, 300));
        let mut big = cell(2, 1000, 800);
        big.ever_placed = true;
        big.fg = true;
        big.frame = Rect { l: 1000, t: 0, r: 2000, b: 800 };
        helper.cells.insert(big);
        helper.place_all(100, &[]);
        helper.update_hidden();
        assert!(helper.cells[2].overflow);
        assert!(helper.cells[1].shown() && !helper.cells[2].shown());
        helper.cells[2].frame = Rect { l: 40, t: 0, r: 1040, b: 800 };
        helper.update_hidden();
        assert!(!helper.cells[1].shown() && helper.cells[2].shown());
    }
}

#[test]
fn a_move_not_due_waits() {
    let mut helper = helper();
    let mut a = cell(1, 400, 300);
    a.placed = true;
    a.move_at = 50;
    a.src_w = 2000;
    helper.cells.insert(a);
    helper.settle(10);
    assert_eq!(helper.cells[1].cell_w, 400);
    assert_eq!(helper.cells[1].move_at, 50);
}

// ================================================================ The screen a layout needs, and Windows' scales
#[test]
fn the_screen_needed_is_even_and_packs_the_windows() {
    // one window: its size and the taskbar's, rounded up to even
    assert_eq!(need_of(&[(1261, 701)], (0, 0), (0, 0), (0, 48)), (1262, 750));
    // two that do not fit side by side in the floor's width: wider by steps of 16 until they do
    assert_eq!(need_of(&[(800, 600), (800, 600)], (1024, 768), (0, 0), (0, 0)), (1616, 768));
    // never past the ceiling
    assert_eq!(need_of(&[(5000, 5000)], (0, 0), (3840, 2160), (0, 0)), (3840, 2160));
    // no windows: the floor
    assert_eq!(need_of(&[], (1280, 720), (0, 0), (0, 40)), (1280, 760));
}

#[test]
fn the_steps_windows_offers() {
    assert_eq!(offered_from(0, 3), (vec![100, 125, 150, 175], 0));
    assert_eq!(offered_from(-2, 1), (vec![100, 125, 150, 175], 2));
    assert_eq!(offered_from(1, 2), (Vec::new(), -1));
    assert_eq!(offered_from(0, 40), (super::display::DPI_STEPS.to_vec(), 0));
}

// ================================================================ Popups' margins
#[test]
fn the_brightness_of_a_pixel() {
    assert_eq!(lum(0), 0);
    assert_eq!(lum(0x00FF_FFFF), 76 + 153 + 25);
    assert_eq!(lum(0x00FF_0000), 76);
}

#[test]
fn a_margin_is_where_the_shadow_ends() {
    let dark = 0x0010_1010;
    let light = 0x00F0_F0F0;
    let mut line = vec![dark; 6];
    line.extend(vec![light; 30]);
    assert_eq!(edge_margin(&line), 6);
    // a light edge has no margin
    assert_eq!(edge_margin(&[light; 20]), 0);
    // all dark says nothing
    assert_eq!(edge_margin(&[dark; 20]), -1);
}

#[test]
fn margins_of_a_picture() {
    let (w, h) = (40, 30);
    let mut px = vec![0x0010_1010u32; (w * h) as usize];
    for y in 3..h - 5 {
        for x in 2..w - 4 {
            px[(y * w + x) as usize] = 0x00F0_F0F0;
        }
    }
    assert_eq!(margins_of(&px, w, h), (2, 3, 4, 5));
    assert!(reads_light(&px, w, h, 2, 3, 4, 5));
    assert!(!is_blank(&px));
    assert!(is_blank(&vec![0xFF00_0000; 100]));
}

// ================================================================ The Start menu and packages
#[test]
fn programs_have_ids_by_their_shortcuts() {
    let folder = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs";
    assert_eq!(app_id(folder, &format!(r"{folder}\Tools\Paint.lnk")).as_deref(), Some("Tools/Paint"));
    assert_eq!(app_id(folder, &format!(r"{folder}\a\b\c\d\e\f.lnk")).as_deref(), Some("a/b/c/d/e/f"));
    assert_eq!(app_id(folder, &format!(r"{folder}\a\b\c\d\e\f\g.lnk")), None);
    assert_eq!(combine(r"C:\x", "y"), r"C:\x\y");
    assert_eq!(combine(r"C:\x\", "y"), r"C:\x\y");
    assert_eq!(combine(r"C:\x", r"D:\y"), r"D:\y");
}

#[test]
fn minor_shortcuts_and_the_order() {
    assert!(is_minor("Uninstall Foo"));
    assert!(is_minor("Foo Release Notes"));
    assert!(!is_minor("Foo"));
    assert_eq!(ordinal_ignore_case("abc", "ABD"), std::cmp::Ordering::Less);
    assert_eq!(ordinal_ignore_case("Zeta", "alpha"), std::cmp::Ordering::Greater);
    // '_' lies between the upper and the lower case letters: upper case first
    assert_eq!(ordinal_ignore_case("a_", "aB"), std::cmp::Ordering::Greater);
    let mut out = String::new();
    app_json(&mut out, "Tools/Paint", "Paint", r"C:\p.exe", "", false);
    assert_eq!(out, r#"{"id":"Tools/Paint","name":"Paint","target":"C:\\p.exe","icon":"","minor":false}"#);
}
