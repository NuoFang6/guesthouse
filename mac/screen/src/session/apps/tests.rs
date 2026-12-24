// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;
#[test]
fn a_viewer_opened_after_a_crash_hears_nothing_of_the_last_session() {
    for left in [
        &b""[..],
        b"stopped\n",
        // The second half of a title cut in the middle of a letter, whole records, and one cut off.
        b"\xbcnchen\"}]}\n{\"t\":\"pong\"}\n{\"t\":\"hello\"}\nstopped\n{\"t\":\"lay",
    ] {
        let (ours, mut helper) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::sync_channel(4);
        reader(ours, 7, tx);
        helper.write_all(left).unwrap();
        helper.write_all(b"ready\n{\"t\":\"pong\"}\n").unwrap();
        for want in ["ready", "{\"t\":\"pong\"}"] {
            let Event::Line(7, line, done) = rx.recv().unwrap() else { panic!("no line") };
            assert_eq!(line, want);
            done.send(()).unwrap();
        }
        drop(helper);
        assert!(matches!(rx.recv().unwrap(), Event::Gone(7)));
    }
}

#[test]
fn the_large_screen_is_let_go_even_when_its_machine_cannot_be_read() {
    let run = tempfile::tempdir().unwrap();
    let gone = || Err("no such machine".to_owned());
    let mut room = None;
    assert!(change_size(gone(), run.path(), SizeChange::Back, &mut room).is_ok(), "nothing to give back");
    assert!(change_size(gone(), run.path(), SizeChange::Large, &mut room).is_err());
    assert!(room.is_some());
    assert!(change_size(gone(), run.path(), SizeChange::Back, &mut room).is_err());
    assert!(room.is_none());
    assert!(Room::take(run.path(), Duration::ZERO).unwrap().is_some());
}

#[test]
fn app_windows_end_waits_only_for_a_helper_that_started() {
    let (socket, peer) = UnixStream::pair().unwrap();
    let mut session = Session::new(socket, program("calc.exe").unwrap());
    assert!(!session.end());
    session.connection.phase = Phase::Running;
    assert!(session.end());
    assert!(session.ending.is_some());
    assert_eq!(control::record(&mut BufReader::new(peer), 1024).unwrap(), "end");
}

#[test]
fn app_windows_launch_budget_includes_queued_and_unanswered_requests() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let req = program("calc.exe").unwrap();
    let mut session = Session::new(socket, req.clone());
    for _ in 1..MAX_LAUNCHES {
        session.launch(req.clone(), false).unwrap();
    }
    assert!(session.launch(req.clone(), false).is_err());
    for request in std::mem::take(&mut session.pending) {
        session.ask(request).unwrap();
    }
    assert!(session.launch(req.clone(), false).is_err());
    session.launches.remove(&1);
    session.launch(req, false).unwrap();
}

#[test]
fn app_windows_launch_while_paused_waits_for_resume() {
    let (socket, peer) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(peer);
    let now = Instant::now();
    let mut session = Session::new(socket, program("calc.exe").unwrap());
    session.pending.clear();
    session.model.hello(&cells::Hello { session: "1".into(), screen: Size { w: 5120, h: 2880 }, scale: 200 });
    session.percent = 200;
    session.launch(program("notepad.exe").unwrap(), true).unwrap();
    assert_eq!(session.pending.len(), 1);
    session.start_pending(now).unwrap();
    assert!(session.pending.is_empty());
    assert!(control::record(&mut reader, 1024).unwrap().contains("notepad.exe"));
}

#[test]
fn app_windows_first_program_waits_for_the_larger_desktop_but_not_for_long() {
    let (socket, peer) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(peer);
    let now = Instant::now();
    let hello = |w, h| cells::Hello { session: "1".into(), screen: Size { w, h }, scale: 200 };
    let mut session = Session::new(socket, program("calc.exe").unwrap());
    session.model.hello(&hello(1920, 1080));
    session.room = Some(now + ROOM_WAIT);
    session.percent = 200;
    session.fit_scale(now).unwrap();
    session.start_pending(now).unwrap();
    session.launch(program("notepad.exe").unwrap(), false).unwrap();
    assert_eq!(session.pending.len(), 2);
    // The size comes first, with a scaling of Windows' own choice.
    session.model.hello(&cells::Hello { scale: 450, ..hello(5120, 2880) });
    for _ in 0..2 {
        session.fit_scale(now).unwrap();
    }
    session.start_pending(now).unwrap();
    assert_eq!(session.pending.len(), 2);
    assert_eq!(control::record(&mut reader, 1024).unwrap(), Request::Scale { percent: 200 }.line(1));
    session.model.hello(&hello(5120, 2880));
    session.start_pending(now).unwrap();
    for name in ["calc.exe", "notepad.exe"] {
        assert!(control::record(&mut reader, 1024).unwrap().contains(name));
    }
    session.model.hello(&hello(1920, 1080));
    session.launch(program("explorer.exe").unwrap(), false).unwrap();
    assert!(control::record(&mut reader, 1024).unwrap().contains("explorer.exe"));
    session.room = Some(now + ROOM_WAIT);
    session.launch(program("calc.exe").unwrap(), false).unwrap();
    session.start_pending(now + ROOM_WAIT).unwrap();
    assert!(session.pending.is_empty() && session.room.is_none());
}

#[test]
fn app_windows_reader_delivers_complete_records_in_order_under_back_pressure() {
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    reader(socket, 7, tx);
    peer.write_all(b"ready\none\ntwo\npartial").unwrap();
    drop(peer);
    for expected in ["ready", "one", "two"] {
        let Event::Line(7, line, done) = rx.recv_timeout(Duration::from_secs(2)).unwrap() else { panic!() };
        assert_eq!(line, expected);
        assert!(rx.try_recv().is_err());
        done.send(()).unwrap();
    }
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Ok(Event::Gone(7))));
}

#[test]
fn app_windows_saved_menu_launch_needs_a_current_catalog_id_and_ignores_target() {
    let (socket, peer) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(peer);
    let mut session = Session::new(socket, program("menu:Tools/Editor").unwrap());
    session.start_program(session.pending[0].clone()).unwrap();
    let line = control::record(&mut reader, 1024).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap(),
        json!({"t":"apps","n":1,"icons":false})
    );
    let id = session.catalog.remove(&1).unwrap();
    let answer = |apps| cells::Answer { re: 1, ok: true, error: String::new(), apps: Some(apps), icon: None };
    assert!(session.launch_from_catalog(&id, answer(vec![])).unwrap().unwrap().contains("no longer"));
    assert!(session.launches.is_empty());
    let app = cells::App {
        id: id.clone(),
        name: "Editor".into(),
        target: "ignored.exe".into(),
        icon: String::new(),
        minor: false,
    };
    assert!(session.launch_from_catalog(&id, answer(vec![app])).unwrap().is_none());
    let line = control::record(&mut reader, 1024).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap(),
        json!({"t":"launch","n":2,"app":"Tools/Editor"})
    );
}

fn notepad() -> cells::Cell {
    let line = include_str!("../../../../../linux/app-core/tests/app_windows_lines/helper-lines.jsonl")
        .lines()
        .nth(2)
        .unwrap();
    let GuestMessage::Layout(layout) = cells::parse_guest_line(line, cells::MOST_LINE_BYTES).unwrap() else {
        panic!()
    };
    layout.cells[0].clone()
}

#[test]
fn app_windows_input_uses_the_real_frame_and_windows_key_codes() {
    use guesthouse_core::input::{Fit, Input};
    let mut editor = notepad();
    editor.cell = cells::Rect { x: 0, y: 0, w: 825, h: 591 };
    editor.frame = cells::Rect { x: 480, y: 30, ..editor.cell };
    let screen = Size { w: 1920, h: 1080 };
    let p = cells::guest_point(&editor, Surface { w: 550., h: 394. }, 150., 254., screen);
    assert_eq!((p.x, p.y), (705, 411));
    let mut input = Input::default();
    let fit = Fit { view_width: 1920., view_height: 1080., picture_width: 1920., picture_height: 1080. };
    let events = input.pointer(fit, p.x.into(), p.y.into());
    assert_eq!(events.len(), 2);
    for (code, qcode) in [(4, "h"), (14, "e"), (37, "l"), (37, "l"), (31, "o")] {
        for down in [true, false] {
            let key = input.key(code, down);
            assert_eq!(key[0]["data"]["key"]["data"], qcode);
            assert_eq!(key[0]["data"]["down"], down);
        }
    }
    assert!(input.release_all().is_empty());
}

#[test]
fn app_windows_fit_only_an_obscured_pair_of_independent_windows() {
    let mut a = notepad();
    a.frame.w = 1250;
    a.resizable = true;
    let mut b = a.clone();
    b.id = "2".into();
    let size = Size { w: 1920, h: 1080 };
    assert!(fit_row(size, &[a.clone(), b.clone()], 150, &[]).is_empty());
    b.state = cells::State::Covered;
    let fit = fit_row(size, &[a.clone(), b.clone()], 150, &[]);
    assert_eq!(fit.len(), 2);
    assert!(fit.iter().all(|r| matches!(r, Request::Resize { w: 952, .. })));
    b.owner = a.id.clone();
    assert!(fit_row(size, &[a.clone(), b.clone()], 150, &[]).is_empty());
    b.owner.clear();
    b.state = cells::State::Minimized;
    assert!(fit_row(size, &[a, b], 150, &[]).is_empty());
}

#[test]
fn app_windows_share_one_row_without_growing_small_or_resizing_fixed_windows() {
    let mut screen = Size { w: 2560, h: 1080 };
    let mut row: Vec<_> = (1..=4).map(|id| cells::Cell { id: id.to_string(), ..notepad() }).collect();
    row[0].frame.w = 360;
    row[1].frame.w = 700;
    row[1].resizable = false;
    row[2].state = cells::State::Covered;
    row[3].frame.h = 701;
    let fit = reveal_for_focus(screen, &row, 150, "3");
    assert_eq!(
        fit,
        [
            Request::Resize { id: "3".into(), w: 734, h: 593 },
            Request::Resize { id: "4".into(), w: 734, h: 701 },
        ]
    );
    // Two rows hold them as they are.
    screen.h = 1440;
    assert!(reveal_for_focus(screen, &row, 150, "3").is_empty());
    screen.h = 1080;
    assert!(fit_row(screen, &row, 250, &[]).is_empty());
    row[2].state = cells::State::Shown;
    assert!(fit_row(screen, &row, 150, &[]).is_empty());
    row[2].overflow = true;
    row[1].frame.w = 2200;
    assert!(fit_row(screen, &row, 150, &[]).is_empty());
}

#[test]
fn app_windows_newcomer_gives_way_before_the_windows_already_open() {
    let screen = Size { w: 5120, h: 2880 };
    let window = |id: &str, w, h| {
        let mut one = cells::Cell { id: id.into(), ..notepad() };
        (one.frame.w, one.frame.h, one.resizable) = (w, h, true);
        one
    };
    let mut row = [window("1", 2978, 1500), window("2", 1272, 1856), window("3", 5120, 2664)];
    row[0].state = cells::State::Covered;
    row[2].overflow = true;
    let [Request::Resize { id, w, h }] = &fit_row(screen, &row, 200, &[])[..] else { panic!() };
    assert!(id == "3" && *w >= 2000 && (960..1392).contains(h), "{id} {w}x{h}");
    // Three as large as that have to share.
    row[0].frame.h = 2664;
    row[1].frame = cells::Rect { w: 1900, h: 2664, ..row[1].frame };
    assert!(fit_row(screen, &row, 200, &[]).len() > 1);
}

#[test]
fn app_windows_newcomer_reported_as_covered_spares_the_open_window() {
    let screen = Size { w: 5120, h: 2880 };
    let mut row = [notepad(), notepad()];
    (row[0].id, row[0].frame.w, row[0].frame.h, row[0].resizable) = ("1".into(), 3000, 1800, true);
    (row[1].id, row[1].frame.w, row[1].frame.h, row[1].resizable) = ("2".into(), 2600, 1800, true);
    row[1].state = cells::State::Covered;
    let fit = fit_row(screen, &row, 200, &["2"]);
    assert!(matches!(&fit[..], [Request::Resize { id, w, .. }] if id == "2" && *w > 2000), "{fit:?}");
}

#[test]
fn app_windows_fits_are_few_for_a_helper_that_renames_its_windows() {
    let now = Instant::now();
    let mut fits = Fits::new(now);
    assert_eq!((0..100).filter(|_| fits.allow(now)).count(), 8);
    assert!(fits.allow(now + Duration::from_secs(1)));
}

#[test]
fn app_windows_a_refused_scale_is_asked_for_again_but_not_forever() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let mut session = Session::new(socket, program("calc.exe").unwrap());
    let screen = Size { w: 5120, h: 2880 };
    session.model.hello(&cells::Hello { session: "1".into(), screen, scale: 450 });
    session.percent = 200;
    let now = Instant::now();
    for _ in 0..20 {
        session.fit_scale(now).unwrap();
        if session.scale.asked.take().is_some() {
            session.scale.refused += 1;
        }
    }
    assert_eq!(session.number, 6);
    session.scale = ScaleAsk { refused: 1, again: Some(now + Duration::from_secs(1)), ..Default::default() };
    session.fit_scale(now).unwrap();
    assert_eq!(session.number, 6);
    session.fit_scale(now + Duration::from_secs(1)).unwrap();
    assert_eq!(session.number, 7);
}

#[test]
fn app_windows_fit_three_large_windows_only_once_and_leave_dialogs_alone() {
    let screen = Size { w: 1920, h: 1080 };
    let mut row: Vec<_> = (1..=5).map(|id| cells::Cell { id: id.to_string(), ..notepad() }).collect();
    row[0].overflow = true;
    row[3].owner = "2".into();
    row[4].state = cells::State::Minimized;
    let requests = fit_row(screen, &row, 150, &[]);
    assert_eq!(requests.len(), 3);
    for (c, req) in row.iter_mut().zip(requests) {
        assert_eq!(req, Request::Resize { id: c.id.clone(), w: 632, h: 593 });
        c.frame.w = 632;
    }
    assert!(fit_row(screen, &row, 150, &[]).is_empty());
}
#[test]
fn app_windows_selecting_a_covered_modal_editor_only_shrinks_the_explorer() {
    let screen = Size { w: 1920, h: 1080 };
    let mut editor = notepad();
    editor.frame.w = 1426;
    editor.resizable = false;
    editor.state = cells::State::Covered;
    let mut explorer = notepad();
    explorer.id = "explorer".into();
    explorer.frame.w = 825;
    explorer.frame.h = 591;
    explorer.overflow = true;
    explorer.resizable = true;
    let cells = [editor, explorer];
    assert!(reveal_for_focus(screen, &cells, 150, "explorer").is_empty());
    assert_eq!(
        reveal_for_focus(screen, &cells, 150, &cells[0].id),
        [Request::Resize { id: "explorer".into(), w: 478, h: 591 }]
    );
}

#[test]
fn app_windows_launch_only_known_programs_or_start_menu_ids() {
    assert_eq!(
        program("notepad.exe"),
        Some(Request::Launch(Launch::Path { path: "notepad.exe".into(), args: String::new() }))
    );
    assert_eq!(
        program("menu:Utilities/Editor"),
        Some(Request::Launch(Launch::App("Utilities/Editor".into())))
    );
    assert_eq!(program("desktop"), None);
    assert_eq!(program("arbitrary.exe"), None);
    assert_eq!(program("menu:"), None);
    assert_eq!(program("menu:/Utilities"), None);
    assert_eq!(program("menu:Tools/Editor\0Other"), None);
    assert_eq!(
        program("menu:aumid:Contoso.Editor_8wekyb3d8bbwe!App"),
        Some(Request::Launch(Launch::App("aumid:Contoso.Editor_8wekyb3d8bbwe!App".into())))
    );
    assert_eq!(program("menu:aumid:Contoso.Editor_8wekyb3d8bbwe!App /c calc"), None);
    assert_eq!(program("aumid:Contoso.Editor_8wekyb3d8bbwe!App"), None);
}

#[test]
fn packaged_entry_launched_only_after_fresh_catalog_match() {
    let (socket, peer) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(peer);
    let aumid = "aumid:Contoso.Editor_8wekyb3d8bbwe!App";
    let mut session = Session::new(socket, program(&format!("menu:{aumid}")).unwrap());
    session.start_program(session.pending[0].clone()).unwrap();
    let line = control::record(&mut reader, 1024).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap(),
        json!({"t":"apps","n":1,"icons":false})
    );
    let id = session.catalog.remove(&1).unwrap();
    let answer = |apps| cells::Answer { re: 1, ok: true, error: String::new(), apps: Some(apps), icon: None };
    // Missing from fresh catalog: refused.
    assert!(session.launch_from_catalog(&id, answer(vec![])).unwrap().unwrap().contains("no longer"));
    // Exact fresh catalog match: launched by opaque app id, never by target.
    let app = cells::App {
        id: aumid.into(),
        name: "Contoso Editor".into(),
        target: r"C:\evil.exe".into(),
        icon: String::new(),
        minor: false,
    };
    assert!(session.launch_from_catalog(&id, answer(vec![app])).unwrap().is_none());
    let line = control::record(&mut reader, 1024).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap(),
        json!({"t":"launch","n":2,"app":aumid})
    );
}

#[test]
fn late_identity_change_requests_fresh_icon() {
    let mut frame = notepad();
    frame.id = "42".into();
    frame.pid = 777;
    frame.exe = "ApplicationFrameHost.exe".into();
    frame.app = r"C:\Windows\System32\ApplicationFrameHost.exe".into();
    frame.name = "Application Frame Host".into();
    let model = model_with(vec![frame.clone()]);

    // Title-only change does not re-request icon.
    let mut same_app = frame.clone();
    same_app.title = "New Title".into();
    let layout_same = cells::Layout { seq: 2, screen: Size { w: 1920, h: 1080 }, cells: vec![same_app] };
    assert!(reidentified_cells(&model, &layout_same).is_empty());

    // Late CoreWindow replaces temporary frame-host identity with real packaged AUMID.
    let mut resolved = frame;
    resolved.app = "aumid:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into();
    resolved.name = "Calculator".into();
    let layout_resolved = cells::Layout { seq: 3, screen: Size { w: 1920, h: 1080 }, cells: vec![resolved] };
    assert_eq!(reidentified_cells(&model, &layout_resolved), vec!["42".to_owned()]);
}

fn model_with(cells: Vec<cells::Cell>) -> Model {
    let mut model = Model::new();
    model.layout(&cells::Layout { seq: 1, screen: Size { w: 1920, h: 1080 }, cells });
    model
}

#[test]
fn denied_close_preserves_window_and_reports_failure() {
    let mut editor = notepad();
    editor.id = "10".into();
    editor.pid = 500;
    let model = model_with(vec![editor]);
    let mut controls = Controls::default();
    let now = Instant::now();
    controls.track(4, &Request::Close { id: "10".into() }, &model, now);
    let outcome = controls.finish(4, false, None, &model);
    assert!(matches!(
        outcome,
        ControlOutcome::Refused {
            kind: "close",
            ref id,
            pid: 500,
            error: Some(_),
            show_screen: true
        } if id == "10"
    ));
    assert!(model.get("10").is_some());
}

#[test]
fn focus_of_disabled_owner_never_replays_into_owner() {
    let mut owner = notepad();
    owner.id = "10".into();
    owner.pid = 500;
    owner.focus = false;
    let mut modal = notepad();
    modal.id = "20".into();
    modal.pid = 500;
    modal.owner = "10".into();
    modal.focus = true;
    let model = model_with(vec![owner, modal]);
    let mut controls = Controls::default();
    let now = Instant::now();
    controls.track(5, &Request::Focus { id: "10".into() }, &model, now);
    let target = answer_target(r#"{"t":"answer","re":5,"ok":true,"target":"20"}"#);
    assert_eq!(target.as_deref(), Some("20"));
    assert_eq!(
        controls.finish(5, true, target.as_deref(), &model),
        ControlOutcome::RedirectedFocus { from: "10".into(), pid: 500, to: Some("20".into()) }
    );
}

#[test]
fn superseded_or_blurred_focus_and_stale_incarnation_are_ignored() {
    let mut a = notepad();
    a.id = "10".into();
    a.pid = 100;
    a.focus = false;
    let mut b = a.clone();
    b.id = "20".into();
    b.pid = 200;
    let model = model_with(vec![a.clone(), b.clone()]);
    let mut controls = Controls::default();

    // Focus A superseded by focus B: late failure of A is ignored; failure of B reports refusal.
    let now = Instant::now();
    controls.track(1, &Request::Focus { id: "10".into() }, &model, now);
    controls.track(2, &Request::Focus { id: "20".into() }, &model, now);
    assert_eq!(controls.finish(1, false, None, &model), ControlOutcome::None);
    assert!(matches!(
        controls.finish(2, false, None, &model),
        ControlOutcome::Refused { kind: "focus", ref id, pid: 200, error: Some(_), show_screen: true }
            if id == "20"
    ));

    // Blur cancels pending focus.
    controls.track(3, &Request::Focus { id: "10".into() }, &model, now);
    controls.track(4, &Request::Blur, &model, now);
    assert_eq!(controls.finish(3, false, None, &model), ControlOutcome::None);

    // Process incarnation change prunes pending close/resize.
    controls.track(5, &Request::Close { id: "10".into() }, &model, now);
    let mut reused = a;
    reused.pid = 999;
    let next = model_with(vec![reused, b]);
    controls.prune(&next);
    assert_eq!(controls.finish(5, false, None, &next), ControlOutcome::None);
}

#[test]
fn denied_user_resize_and_minimize_reconcile_without_modal_error() {
    let mut editor = notepad();
    editor.id = "10".into();
    editor.pid = 500;
    editor.state = cells::State::Shown;
    let model = model_with(vec![editor]);
    let mut controls = Controls::default();

    let now = Instant::now();
    controls.track(1, &Request::Resize { id: "10".into(), w: 200, h: 200 }, &model, now);
    assert_eq!(
        controls.finish(1, false, None, &model),
        ControlOutcome::Refused {
            kind: "resize",
            id: "10".into(),
            pid: 500,
            error: None,
            show_screen: false,
        }
    );

    controls.track(2, &Request::Minimize { id: "10".into() }, &model, now);
    assert_eq!(
        controls.finish(2, false, None, &model),
        ControlOutcome::Refused {
            kind: "minimize",
            id: "10".into(),
            pid: 500,
            error: None,
            show_screen: false,
        }
    );
}

#[test]
fn app_windows_blur_serializes_and_older_helper_refusal_is_harmless() {
    let (socket, peer) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(peer);
    let mut session = Session::new(socket, program("notepad.exe").unwrap());
    session.ask(Request::Blur).unwrap();
    let line = control::record(&mut reader, 1024).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap(), json!({"t":"blur","n":1}));
    // An older helper that does not know "blur" answers ok:false; the session continues cleanly.
    let now = Instant::now();
    assert!(session.connection.receive("ready", now).unwrap().is_none());
    let hello = cells::hello_line("s1", Size { w: 1920, h: 1080 }, 150);
    assert!(matches!(session.connection.receive(&hello, now), Ok(Some(GuestMessage::Hello(_)))));
    let refusal = cells::answer_line(1, false, "this helper does not know the request blur");
    let msg = session.connection.receive(&refusal, now).unwrap().unwrap();
    let GuestMessage::Answer(a) = msg else { panic!("expected answer") };
    assert!(
        !a.ok
            && !session.catalog.contains_key(&a.re)
            && !session.icons.contains(a.re)
            && !session.launches.contains(&a.re)
    );
}

#[test]
fn app_windows_text_serializes_unicode_and_older_helper_refusal_is_harmless() {
    let (socket, peer) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(peer);
    let mut session = Session::new(socket, program("notepad.exe").unwrap());
    session.ask(Request::Text { id: "65814".into(), text: "@é€😀".into() }).unwrap();
    let line = control::record(&mut reader, 1024).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap(),
        json!({"id":"65814","t":"text","n":1,"text":"@é€😀"})
    );
    session.ask(Request::Text { id: String::new(), text: "ok".into() }).unwrap();
    let legacy = control::record(&mut reader, 1024).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&legacy).unwrap(),
        json!({"t":"text","n":2,"text":"ok"})
    );
    let now = Instant::now();
    assert!(session.connection.receive("ready", now).unwrap().is_none());
    let hello = cells::hello_line("s1", Size { w: 1920, h: 1080 }, 150);
    assert!(matches!(session.connection.receive(&hello, now), Ok(Some(GuestMessage::Hello(_)))));
    let refusal = cells::answer_line(1, false, "this helper does not know the request text");
    let GuestMessage::Answer(a) = session.connection.receive(&refusal, now).unwrap().unwrap() else {
        panic!("expected answer")
    };
    assert!(!a.ok && !session.launches.contains(&a.re));
}

#[test]
fn app_windows_text_action_splits_long_unicode_at_scalar_boundaries() {
    let emoji65 = "😀".repeat(65);
    let reqs = text_requests(&format!("65814\n{emoji65}"));
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0], Request::Text { id: "65814".into(), text: "😀".repeat(64) });
    assert_eq!(reqs[1], Request::Text { id: "65814".into(), text: "😀".into() });

    let shifted = format!("a{}", "😀".repeat(65));
    let reqs = text_requests(&format!("65814\n{shifted}"));
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0], Request::Text { id: "65814".into(), text: format!("a{}", "😀".repeat(63)) });
    assert_eq!(reqs[1], Request::Text { id: "65814".into(), text: "😀😀".into() });
    for req in &reqs {
        let Request::Text { text, .. } = req else { panic!() };
        assert!(text.encode_utf16().count() <= 128);
    }
    assert!(text_requests("bad\nabc").is_empty());
    assert!(text_requests("65814\nab\nc").is_empty());
    assert_eq!(text_requests("legacy"), vec![Request::Text { id: String::new(), text: "legacy".into() }]);
}

#[test]
fn old_layout_cannot_release_queued_keys_before_newest_focus_answer() {
    let mut a = notepad();
    a.id = "10".into();
    a.pid = 100;
    a.focus = true;
    let mut b = a.clone();
    b.id = "20".into();
    b.pid = 200;
    b.focus = false;
    let mut model = model_with(vec![a.clone(), b.clone()]);
    let mut controls = Controls::default();
    let t0 = Instant::now();

    // User selects B; focus request #10 is in flight.
    controls.track(10, &Request::Focus { id: "20".into() }, &model, t0);
    assert!(controls.has_pending_focus());

    // An earlier layout arrives claiming B has focus while Windows has already gone to A.
    let mut stale_a = a.clone();
    stale_a.focus = false;
    let mut stale_b = b.clone();
    stale_b.focus = true;
    model.layout(&cells::Layout { seq: 2, screen: Size { w: 1920, h: 1080 }, cells: vec![stale_a, stale_b] });
    controls.on_layout(&model);

    // Focus stays withheld while #10 is pending, so AppKit cannot replay queued keys.
    let ui_cells = cells_for_ui(model.cells(), controls.has_pending_focus(), controls.suppressed_focus());
    assert!(ui_cells.iter().all(|c| !c.focus));

    // Refusal still fires despite the stale layout, and suppresses stale B.focus until the next layout.
    assert!(matches!(
        controls.finish(10, false, None, &model),
        ControlOutcome::Refused { kind: "focus", ref id, pid: 200, error: Some(_), show_screen: true }
            if id == "20"
    ));
    assert!(!controls.has_pending_focus());
    let after_refusal =
        cells_for_ui(model.cells(), controls.has_pending_focus(), controls.suppressed_focus());
    assert!(after_refusal.iter().all(|c| !c.focus));

    // A fresh layout after the refusal clears suppression.
    model.layout(&cells::Layout {
        seq: 3,
        screen: Size { w: 1920, h: 1080 },
        cells: vec![a.clone(), b.clone()],
    });
    controls.on_layout(&model);
    assert!(controls.suppressed_focus().is_none());

    // When #11 succeeds and the model already shows B focused, ConfirmedFocus releases it.
    controls.track(11, &Request::Focus { id: "20".into() }, &model, t0);
    let mut b_foc = b.clone();
    b_foc.focus = true;
    let mut a_unfoc = a.clone();
    a_unfoc.focus = false;
    model.layout(&cells::Layout { seq: 4, screen: Size { w: 1920, h: 1080 }, cells: vec![a_unfoc, b_foc] });
    controls.on_layout(&model);
    assert!(
        cells_for_ui(model.cells(), controls.has_pending_focus(), controls.suppressed_focus())
            .iter()
            .all(|c| !c.focus)
    );
    assert_eq!(controls.finish(11, true, None, &model), ControlOutcome::ConfirmedFocus);
    let released = cells_for_ui(model.cells(), controls.has_pending_focus(), controls.suppressed_focus());
    assert!(released.iter().any(|c| c.id == "20" && c.focus));
}

#[test]
fn older_helper_modal_redirect_and_unanswered_focus_stay_safe() {
    let mut owner = notepad();
    owner.id = "10".into();
    owner.pid = 500;
    owner.focus = false;
    let mut modal = notepad();
    modal.id = "20".into();
    modal.pid = 500;
    modal.owner = "10".into();
    modal.focus = true;
    let model = model_with(vec![owner, modal]);
    let mut controls = Controls::default();
    let t0 = Instant::now();

    // Older helper answers ok:true without "target" when modal dialog took focus.
    controls.track(1, &Request::Focus { id: "10".into() }, &model, t0);
    assert_eq!(controls.finish(1, true, None, &model), ControlOutcome::ConfirmedFocus);
    let ui = cells_for_ui(model.cells(), controls.has_pending_focus(), controls.suppressed_focus());
    assert!(ui.iter().any(|c| c.id == "20" && c.focus));
    assert!(ui.iter().any(|c| c.id == "10" && !c.focus));

    // If a helper never answers a focus request, hold expires after FOCUS_HOLD_MAX with focus suppressed.
    controls.track(2, &Request::Focus { id: "10".into() }, &model, t0);
    assert!(!controls.expire_focus(t0 + Duration::from_secs(1)));
    assert!(controls.has_pending_focus());
    assert!(controls.expire_focus(t0 + FOCUS_HOLD_MAX));
    assert!(!controls.has_pending_focus());
    assert_eq!(controls.suppressed_focus(), Some(&("10".to_owned(), 500)));
}

#[test]
fn late_frame_host_icon_is_dropped_after_identity_changes() {
    let mut frame = notepad();
    frame.id = "42".into();
    frame.pid = 700;
    frame.exe = "ApplicationFrameHost.exe".into();
    frame.app = r"C:\Windows\System32\ApplicationFrameHost.exe".into();
    let mut model = model_with(vec![frame.clone()]);
    let mut icons = PendingIcons::default();

    // Request #1 made while the window still had the frame-host identity.
    icons.track(1, model.get("42").unwrap());
    assert_eq!(icons.len(), 1);

    // Identity changes to the packaged Store program; PID stays the same.
    let mut resolved = frame;
    resolved.app = "aumid:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into();
    resolved.name = "Calculator".into();
    model.layout(&cells::Layout { seq: 2, screen: Size { w: 1920, h: 1080 }, cells: vec![resolved] });
    icons.prune(&model);
    assert!(!icons.contains(1));

    // Fresh request #2 made under the resolved identity.
    icons.track(2, model.get("42").unwrap());
    assert_eq!(icons.len(), 1);
    // Late answer for #1 is dropped; answer for #2 is accepted.
    assert_eq!(icons.take(1, &model), None);
    assert_eq!(icons.take(2, &model), Some(("42".to_owned(), 700)));
    assert_eq!(icons.len(), 0);
}

#[test]
fn repeated_app_changes_keep_at_most_one_pending_icon_per_window() {
    let mut cells = Vec::new();
    for i in 0..32u32 {
        let mut c = notepad();
        c.id = (100 + i).to_string();
        c.pid = 1000 + i;
        c.app = format!("app-0-{i}");
        cells.push(c);
    }
    let mut model = model_with(cells.clone());
    let mut icons = PendingIcons::default();
    let mut req = 0u64;

    for round in 1..=20u32 {
        for c in &mut cells {
            c.app = format!("app-{round}-{}", c.id);
        }
        model.layout(&cells::Layout {
            seq: u64::from(round) + 1,
            screen: Size { w: 1920, h: 1080 },
            cells: cells.clone(),
        });
        icons.prune(&model);
        for c in &cells {
            req += 1;
            icons.track(req, model.get(&c.id).unwrap());
        }
        // Even without any answers, pending icon requests never exceed the 32 windows.
        assert_eq!(icons.len(), 32);
        assert_eq!(icons.by_window.len(), 32);
    }
    // Only the latest request per window can still match.
    assert_eq!(icons.take(1, &model), None);
    assert_eq!(icons.take(req, &model), Some(("131".to_owned(), 1031)));
}

#[test]
fn error_gate_limits_bursts_and_repeated_refusals() {
    let mut gate = ErrorGate::default();
    let t0 = Instant::now();

    // First refusal is shown; simultaneous refusals from other windows are suppressed.
    assert!(gate.allow(t0));
    assert!(!gate.allow(t0 + Duration::from_millis(50)));
    assert!(!gate.allow(t0 + Duration::from_secs(2)));

    // After cooldown, up to MAX_IN_WINDOW sheets can appear across the 30 s window.
    assert!(gate.allow(t0 + Duration::from_secs(3)));
    assert!(!gate.allow(t0 + Duration::from_secs(5)));
    assert!(gate.allow(t0 + Duration::from_secs(6)));

    // A fourth refusal inside the 30 s window is suppressed even after cooldown.
    assert!(!gate.allow(t0 + Duration::from_secs(12)));
    assert!(!gate.allow(t0 + Duration::from_secs(29)));

    // Once the first alert ages out of the 30 s window, a new sheet is allowed again.
    assert!(gate.allow(t0 + Duration::from_secs(30)));
}
