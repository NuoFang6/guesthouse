//! Tests of what has no Windows in it: the messages, the JSON and XML read, the cells' order and
//! placement, the screen a layout needs, popups' margins, and the proof on a loopback connection.

use super::apps::{
    app_id, app_json, combine, is_minor, logo_score, manifest_display_name, manifest_logos,
    ordinal_ignore_case,
};
use super::display::{display_line, need_of, offered_from};
use super::json::{Value, num, parse_object, text};
use super::link::{
    Lines, answer_caller, answer_line, cell_json, hello_line, js, layout_cells, state_of, still,
};
use super::native::{Hwnd, Rect, WS_THICKFRAME};
use super::place::{hit, packs_into};
use super::popups::{edge_margin, is_blank, lum, margins_of, reads_light};
use super::state::*;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize};
use std::sync::{Arc, Mutex};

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
    Cell { src, active: true, cell_w: w, cell_h: h, src_w: w, src_h: h, ..Cell::default() }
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
    cell_json(&mut out, &c, 1, 2, 8);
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
    cell_json(&mut out, &c, 1, 2, 0);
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
    assert_eq!(state_of(&popup), "shown");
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
fn the_layout_takes_popups_only_with_their_windows() {
    let mut cells = Cells::default();
    let mut window = cell(10, 300, 200);
    window.in_done = true;
    window.id_settled = true;
    window.ever_placed = true;
    window.told = true;
    window.order = 2;
    let mut popup = cell(11, 50, 50);
    popup.popup = true;
    popup.in_done = true;
    popup.id_settled = true;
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
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800), vec![12, 10, 11]);
    // the window goes, and its popups with it
    cells[10].active = false;
    assert_eq!(layout_cells(&mut cells, 0, 1000, 800), Vec::<Hwnd>::new());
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
fn a_settled_resize_keeps_its_place_when_it_fits() {
    let mut helper = helper();
    let mut a = cell(1, 400, 300);
    a.placed = true;
    a.move_at = 5;
    a.want_w = 450;
    a.want_h = 300;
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
    helper.cells[1].want_w = 700;
    helper.settle(10);
    assert!(!helper.cells[1].placed);
    assert_eq!(helper.cells[1].cell_w, 700);
}

#[test]
fn a_move_not_due_waits() {
    let mut helper = helper();
    let mut a = cell(1, 400, 300);
    a.placed = true;
    a.move_at = 50;
    a.want_w = 2000;
    a.want_h = 300;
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

const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
  <Properties>
    <DisplayName>ms-resource:PackageName</DisplayName>
    <Logo>Assets\StoreLogo.png</Logo>
  </Properties>
  <Applications>
    <Application Id="First">
      <uap:VisualElements DisplayName="First app" Square44x44Logo="Assets\Small.png" Square150x150Logo="Assets\Big.png"/>
    </Application>
    <Application Id="Second">
      <uap:VisualElements DisplayName="Second &amp; more"/>
    </Application>
    <Application Id="Third"/>
  </Applications>
</Package>"#;

#[test]
fn a_manifest_names_its_apps() {
    let document = super::xml::parse(MANIFEST).unwrap();
    assert_eq!(manifest_display_name(&document, "First"), "First app");
    assert_eq!(manifest_display_name(&document, "Second"), "Second & more");
    assert_eq!(manifest_display_name(&document, ""), "First app");
    // an app with no name of its own has the package's
    assert_eq!(manifest_display_name(&document, "Third"), "ms-resource:PackageName");
    assert_eq!(manifest_display_name(&document, "Missing"), "ms-resource:PackageName");
    assert_eq!(manifest_logos(&document, ""), vec![r"Assets\Small.png", r"Assets\Big.png"]);
    assert!(super::xml::parse("<a><b></a>").is_none());
}

#[test]
fn the_logo_nearest_the_size() {
    // at or above the size wins over below it, unplated wins a tie
    assert!(logo_score(64, 48, "x.png") < logo_score(44, 48, "x.png"));
    assert!(
        logo_score(48, 48, "Small.targetsize-48_altform-unplated.png")
            < logo_score(48, 48, "Small.targetsize-48.png")
    );
    assert!(logo_score(48, 48, "x.png") < logo_score(64, 48, "x.png"));
}

// ================================================================ The proof, on a loopback connection
#[test]
fn the_proof_on_a_connection() {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    let key = "ab".repeat(32);
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { return };
    let address = listener.local_addr().unwrap();
    let caller_key = key.clone();
    let caller = std::thread::spawn(move || {
        let stream = TcpStream::connect(address).unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut lines = Lines::new(stream);
        let helper_nonce = lines.read_line(256, None).unwrap();
        let mine = "c".repeat(32);
        let proof = crate::viewer::proof(&caller_key, &format!("caller {helper_nonce} {mine}"));
        writer.write_all(format!("{mine} {proof} side\n").as_bytes()).unwrap();
        let answer = lines.read_line(256, None).unwrap();
        crate::viewer::proof_holds(&caller_key, &format!("helper {mine} {helper_nonce}"), &answer)
    });
    let (mut stream, _) = listener.accept().unwrap();
    let mut lines = Lines::new(stream.try_clone().unwrap());
    let more = answer_caller(&mut stream, &mut lines, &key, &"d".repeat(32));
    assert_eq!(more, Some(vec!["side".to_owned()]));
    assert!(caller.join().unwrap());
}

#[test]
fn a_wrong_proof_is_refused() {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { return };
    let address = listener.local_addr().unwrap();
    let caller = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(format!("{} {}\n", "c".repeat(32), "0".repeat(64)).as_bytes()).unwrap();
        stream
    });
    let (mut stream, _) = listener.accept().unwrap();
    let mut lines = Lines::new(stream.try_clone().unwrap());
    assert_eq!(answer_caller(&mut stream, &mut lines, &"ab".repeat(32), &"d".repeat(32)), None);
    drop(caller.join());
}

#[test]
fn a_line_too_long_is_refused() {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { return };
    let address = listener.local_addr().unwrap();
    let caller = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(b"short\r\n").unwrap();
        stream.write_all(&[b'x'; 300]).unwrap();
        stream.write_all(b"\n").unwrap();
        stream
    });
    let (stream, _) = listener.accept().unwrap();
    let mut lines = Lines::new(stream);
    assert_eq!(lines.read_line(256, None).as_deref(), Some("short"));
    assert_eq!(lines.read_line(256, None), None);
    drop(caller.join());
}
