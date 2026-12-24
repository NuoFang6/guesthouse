use super::*;
use guesthouse_app_core::app_windows::{Caption, Hello, Layout, Rect};

#[test]
fn windows_follows_the_focused_monitor_once_it_has_stayed() {
    let steps = [100, 125, 150, 175, 200];
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut follow = ScaleFollow::default();
    assert_eq!(follow.look(Some(1.5), 100, &steps, at(0)), None, "just seen");
    assert_eq!(follow.look(Some(1.5), 100, &steps, at(900)), None, "not still long enough");
    assert_eq!(follow.look(Some(1.5), 100, &steps, at(1000)), Some(150));
    assert_eq!(follow.look(Some(1.5), 100, &steps, at(1300)), None, "asked once");
    assert_eq!(follow.look(Some(1.5), 150, &steps, at(1500)), None, "taken");
    assert_eq!(follow.look(Some(1.3), 150, &steps, at(2000)), None);
    assert_eq!(follow.look(Some(1.3), 150, &steps, at(3000)), Some(125), "the nearest step");
    assert_eq!(follow.look(Some(1.3), 150, &steps, at(14000)), Some(125), "asked again when not taken");
    assert!(!follow.pending(150, at(14100)), "a step Windows does not take is not waited for");
    assert_eq!(follow.look(Some(1.75), 125, &steps, at(20000)), None);
    assert!(follow.pending(125, at(20500)), "Windows is on its way to 175 %");
    assert!(!follow.pending(175, at(21500)), "and there");
}

#[test]
fn the_first_step_of_a_link_is_asked_for_at_once_and_also_when_windows_has_it() {
    let steps = [100, 125, 150, 175, 200];
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut follow = ScaleFollow::default();
    follow.link_up();
    assert_eq!(follow.look(Some(1.3), 200, &[], at(0)), None, "the helper has not said its steps");
    assert_eq!(follow.look(Some(1.3), 200, &steps, at(15)), Some(125), "no wait");
    assert_eq!(follow.look(Some(1.3), 200, &steps, at(30)), None, "asked once");
    assert_eq!(follow.look(Some(1.3), 125, &steps, at(600)), None, "taken");
    assert_eq!(follow.look(Some(1.5), 125, &steps, at(700)), None, "another monitor waits as ever");
    assert_eq!(follow.look(Some(1.5), 125, &steps, at(1700)), Some(150));
    follow.link_up();
    assert_eq!(follow.look(Some(1.5), 150, &steps, at(2000)), Some(150), "said again to a new link");
    assert_eq!(follow.look(Some(1.5), 150, &steps, at(2015)), None);
}

#[test]
fn a_window_that_opens_waits_for_a_larger_screen_and_not_for_ever() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let size = |w, h| Size { w, h };
    let (small, large) = (size(2560, 1488), size(3200, 1488));
    let mut follow = SizeFollow::default();
    assert!(!follow.is_changing(small, at(0)), "nothing is known yet");
    assert_eq!(follow.look(Some(large), small, false, at(0)), None);
    assert!(follow.is_changing(small, at(10)), "about to be asked for");
    assert_eq!(follow.look(Some(large), small, false, at(100)), Some(large));
    assert!(follow.is_changing(small, at(900)));
    assert!(!follow.is_changing(large, at(950)), "it is there");
    assert!(follow.is_changing(small, at(2500)));
    assert!(!follow.is_changing(small, at(2600)), "Windows did not take it");
    assert_eq!(follow.look(Some(small), large, false, at(3000)), None);
    assert!(!follow.is_changing(large, at(3100)), "a smaller one is seconds away");
    assert_eq!(follow.look(Some(small), large, false, at(8000)), Some(small));
    assert!(follow.is_changing(large, at(8900)), "and is waited for once it was asked for");
    assert!(!follow.is_changing(small, at(9000)));
}

#[test]
fn a_screen_the_helper_names_before_its_frames_come_is_settled_too() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let (old, new) = (Size { w: 3840, h: 2208 }, Size { w: 6080, h: 2220 });
    let mut between = BetweenModes::default();
    assert!(!between.holds(old, old, at(0)));
    assert!(!between.holds(new, new, at(10)), "without the helper's word nothing is between");
    between.screen_changed(at(20));
    assert!(between.holds(new, new, at(30)), "the first frame of the new screen is not shown at once");
    assert!(between.holds(new, new, at(170)));
    assert!(!between.holds(new, new, at(180)), "settled, 150 ms after the first");
    assert!(between.is_still());
    // The frames came first, as they mostly do: the helper's word starts the settling anew.
    assert!(between.holds(new, old, at(1000)));
    between.screen_changed(at(1100));
    assert!(between.holds(new, new, at(1110)));
    assert!(!between.holds(new, new, at(1260)));
}

#[test]
fn the_frames_between_two_modes_are_left_out_and_no_others() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let (old, new) = (Size { w: 1920, h: 1140 }, Size { w: 3072, h: 1140 });
    let mut between = BetweenModes::default();
    assert!(!between.holds(old, old, at(0)), "nothing changes");
    assert!(between.holds(new, old, at(100)), "the frames are the new mode's, the cells the old one's");
    assert!(between.holds(old, new, at(200)), "or the other way round");
    assert!(between.holds(new, new, at(300)), "they agree, and the helper places its pictures");
    assert!(between.holds(new, new, at(440)));
    assert!(!between.holds(new, new, at(450)), "settled");
    assert!(!between.holds(new, new, at(460)));
    // A helper and frames that never agree are shown all the same after a while.
    assert!(between.holds(old, new, at(1000)));
    assert!(between.holds(old, new, at(4900)));
    assert!(!between.holds(old, new, at(5000)));
    assert!(!between.holds(old, new, at(9000)));
    assert!(!between.holds(new, new, at(9100)), "and that wait is not served twice");
    assert!(between.holds(old, new, at(9200)), "the next change is a new one");
}

#[test]
fn a_mode_that_begins_with_two_frames_and_no_more_is_taken_for_black_longer() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let (old, new) = (Size { w: 1920, h: 1080 }, Size { w: 2560, h: 1488 });
    let mut between = BetweenModes::default();
    for ms in [0, 7, 500] {
        between.frame_came(old, at(ms));
    }
    assert_eq!(between.still_for(at(500)), LEFT_OUT_STILL);
    between.frame_came(new, at(1000));
    assert_eq!(between.still_for(at(1000)), BLACK_STILL, "one frame");
    between.frame_came(new, at(1004));
    assert_eq!(between.still_for(at(1004)), BLACK_STILL, "two at once");
    between.frame_came(new, at(1004));
    assert_eq!(between.still_for(at(1004)), BLACK_STILL, "looked at again, it is no later frame");
    between.frame_came(new, at(1099));
    assert_eq!(between.still_for(at(1099)), BLACK_STILL, "a slow card spreads them");
    between.frame_came(new, at(1105));
    assert_eq!(between.still_for(at(1105)), LEFT_OUT_STILL, "Windows goes on drawing");
    // The end of the wait forgets the change and not the frames: a new scale has the same size.
    between.screen_changed(at(1100));
    assert!(between.holds(new, new, at(1110)));
    assert!(!between.holds(new, new, at(1300)));
    between.frame_came(new, at(5000));
    assert_eq!(between.still_for(at(5000)), LEFT_OUT_STILL);
}

#[test]
fn a_frame_that_stays_the_newest_is_not_taken_for_black_for_ever() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let (old, new) = (Size { w: 1920, h: 1080 }, Size { w: 2560, h: 1488 });
    assert!(BetweenModes::default().may_be_black(at(0)), "no frame has come at all");
    let mut between = BetweenModes::default();
    between.frame_came(old, at(0));
    assert!(!between.may_be_black(at(0)), "a viewer that starts finds what the screen shows");
    between.frame_came(new, at(1000));
    assert!(between.may_be_black(at(3190)));
    assert!(!between.may_be_black(at(3200)), "nothing followed, so that is the screen");
    let mut between = BetweenModes::default();
    between.screen_changed(at(0));
    between.frame_came(new, at(100));
    assert!(between.may_be_black(at(100)), "the helper told of the change before any frame came");
}

#[test]
fn a_late_frame_of_the_new_screen_is_not_cut_before_it_is_shown() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let (old, new) = (Size { w: 1920, h: 1080 }, Size { w: 2560, h: 1488 });
    let mut between = BetweenModes::default();
    between.frame_came(old, at(0));
    between.screen_changed(at(0));
    between.frame_came(new, at(3500));
    assert!(between.holds(new, new, at(3500)));
    assert!(between.leaves_out(at(5600)), "it may be black, and the windows have the one before");
    assert!(!between.leaves_out(at(5700)));
    assert!(!between.holds(new, new, at(5700)), "and then it is shown");
    // One that comes after the longest wait is not shown at once either.
    between.screen_changed(at(10_000));
    between.frame_came(old, at(14_100));
    assert!(between.holds(old, old, at(14_100)));
    assert!(between.leaves_out(at(14_200)));
}

#[test]
fn a_window_that_stands_still_is_not_waited_for_as_long_as_a_black_one() {
    let ms = Duration::from_millis;
    let (lately, long_ago) = (Some(ms(100)), Some(ms(1500)));
    assert!(!waits_for_picture(true, ms(0), None, true), "its picture has come");
    assert!(waits_for_picture(true, ms(299), lately, false));
    assert!(!waits_for_picture(true, ms(300), lately, false), "Character Map is drawn once");
    assert!(waits_for_picture(true, ms(2900), long_ago, false), "it cannot be in a frame that old");
    assert!(waits_for_picture(true, ms(1700), lately, true), "the frame there is may be black");
    assert!(!waits_for_picture(false, ms(0), long_ago, false), "it was there before the viewer");
    assert!(waits_for_picture(false, ms(0), long_ago, true));
}

#[test]
fn frames_are_left_out_from_a_new_scale_until_its_layout() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let screen = Size { w: 2880, h: 1140 };
    let mut between = BetweenModes::default();
    assert!(!between.holds(screen, screen, at(0)));
    between.scale_asked(10, Some(7), at(100));
    assert!(!between.is_still());
    between.layout_is(Some(7));
    assert!(between.holds(screen, screen, at(200)), "the cells are still those of the old scale");
    assert!(between.holds(screen, screen, at(1900)));
    between.layout_is(Some(8));
    assert!(between.holds(screen, screen, at(2000)), "its layout has come, and the pictures settle");
    assert!(!between.holds(screen, screen, at(2150)));
    assert!(between.is_still());
    between.scale_asked(11, Some(8), at(3000));
    assert!(between.holds(screen, screen, at(6900)));
    assert!(!between.holds(screen, screen, at(7000)), "a layout that never comes is not waited for longer");
    assert!(!between.holds(screen, screen, at(7100)));
    between.scale_asked(12, Some(8), at(8000));
    // A refusal for an unrelated request (such as a superseded focus or resize) keeps the scale guard.
    between.scale_refused(11);
    between.scale_refused(13);
    assert!(between.holds(screen, screen, at(8010)));
    assert!(
        between.holds(screen, screen, at(8200)),
        "unrelated refusal must not let frames proceed with old crops after MODE_SETTLE"
    );
    between.scale_refused(12);
    assert!(between.holds(screen, screen, at(8210)));
    assert!(!between.holds(screen, screen, at(8400)), "a scale Windows did not take ends it too");
}

#[test]
fn a_frame_of_the_layout_before_keeps_its_cut_for_that_time_and_no_longer() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let (old, new) = (Size { w: 4480, h: 1140 }, Size { w: 5440, h: 1152 });
    let mut between = BetweenModes::default();
    assert!(!between.leaves_out(at(0)));
    between.scale_asked(20, Some(7), at(100));
    assert!(between.leaves_out(at(100)));
    between.layout_is(Some(8));
    between.screen_changed(at(900));
    assert!(between.holds(old, new, at(1000)));
    assert!(between.leaves_out(at(1900)), "the layout is the new scale's and the frame the old one's");
    assert!(between.holds(new, new, at(2000)));
    assert!(!between.holds(new, new, at(2150)));
    assert!(!between.leaves_out(at(2150)), "a frame has been shown again");
    // With no frame at all to end it, that time ends by itself.
    between.screen_changed(at(3000));
    assert!(between.leaves_out(at(6900)));
    assert!(!between.leaves_out(at(7000)));
}

#[test]
fn windows_is_left_alone_with_no_focus_or_no_steps() {
    let start = Instant::now();
    let later = start + Duration::from_secs(5);
    let mut follow = ScaleFollow::default();
    assert_eq!(follow.look(None, 100, &[100, 125], start), None);
    assert_eq!(follow.look(None, 100, &[100, 125], later), None);
    assert_eq!(follow.look(Some(2.0), 100, &[], start), None);
    assert_eq!(follow.look(Some(2.0), 100, &[], later), None);
    let mut follow = ScaleFollow::default();
    assert_eq!(follow.look(Some(1.5), 100, &[100, 125, 150], start), None);
    assert_eq!(follow.look(Some(1.0), 100, &[100, 125, 150], start + Duration::from_millis(800)), None);
    assert_eq!(
        follow.look(Some(1.5), 100, &[100, 125, 150], start + Duration::from_millis(1600)),
        None,
        "a focus that went back and forth starts again"
    );
}

#[test]
fn with_no_focus_windows_follows_the_monitor_its_windows_are_on() {
    assert_eq!(scale_to_follow(Some(2.0), &[1.3, 1.3], Some(1.0)), Some(2.0), "the focused window's");
    assert_eq!(scale_to_follow(None, &[1.3, 1.0, 1.3], Some(1.0)), Some(1.3), "most of the windows'");
    assert_eq!(scale_to_follow(None, &[1.0, 1.3], Some(1.5)), Some(1.0), "the first of a tie");
    assert_eq!(scale_to_follow(None, &[], Some(1.3)), Some(1.3), "the largest monitor's");
    assert_eq!(scale_to_follow(None, &[], None), None);
}

#[test]
fn a_new_screen_mode_asks_for_the_step_again_at_once() {
    let steps = [100, 125, 150, 175, 200];
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut follow = ScaleFollow::default();
    assert_eq!(follow.look(Some(1.3), 100, &steps, at(0)), None);
    assert_eq!(follow.look(Some(1.3), 100, &steps, at(1000)), Some(125));
    // Taken, then a new mode makes Windows 200 % again.
    assert_eq!(follow.look(Some(1.3), 125, &steps, at(1500)), None);
    follow.screen_changed();
    assert_eq!(follow.look(Some(1.3), 200, &steps, at(2000)), Some(125), "not ten seconds later");
}

#[test]
fn the_screen_grows_soon_and_shrinks_late_to_what_the_windows_need() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let small = Size { w: 1920, h: 1080 };
    let large = Size { w: 3200, h: 1080 };
    let mut follow = SizeFollow::default();
    let mut look = |need, screen, ms| follow.look(need, screen, false, at(ms));
    assert_eq!(look(None, small, 0), None, "the helper has not said");
    assert_eq!(look(Some(small), small, 0), None, "it has what it needs");
    assert_eq!(look(Some(large), small, 100), None, "just seen");
    assert_eq!(look(Some(large), small, 600), Some(large), "grows after half a second");
    assert_eq!(look(Some(large), small, 700), None, "asked once");
    assert_eq!(look(Some(small), large, 1000), None);
    assert_eq!(look(Some(small), large, 4000), None, "shrinks only after five seconds");
    assert_eq!(look(Some(small), large, 6000), Some(small));
    assert_eq!(look(Some(small), large, 22000), Some(small), "asked again when not taken");
}

#[test]
fn the_first_size_is_set_at_once_when_it_is_smaller_too() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let machine = Size { w: 3840, h: 2160 };
    let need = Size { w: 2560, h: 1488 };
    let mut follow = SizeFollow::default();
    assert_eq!(follow.look(Some(need), machine, false, at(0)), None);
    assert!(follow.is_changing(machine, at(50)), "a window that opens now waits for it");
    assert_eq!(follow.look(Some(need), machine, false, at(100)), Some(need), "no window is there yet");
    let large = Size { w: 5120, h: 1488 };
    assert_eq!(follow.look(Some(large), need, false, at(3000)), None);
    assert_eq!(follow.look(Some(large), need, false, at(3100)), Some(large));
    assert_eq!(follow.look(Some(need), large, false, at(9000)), None);
    assert_eq!(follow.look(Some(need), large, false, at(9100)), None, "later ones wait as ever");
    assert_eq!(follow.look(Some(need), large, false, at(14000)), Some(need));
    // A viewer that starts with windows open and a screen that fits them has no first size to set.
    let mut later = SizeFollow::default();
    assert_eq!(later.look(Some(machine), machine, false, at(0)), None);
    assert_eq!(later.look(Some(need), machine, false, at(60_000)), None);
    assert_eq!(later.look(Some(need), machine, false, at(60_100)), None, "a window was closed");
    assert_eq!(later.look(Some(need), machine, false, at(65_000)), Some(need));
    let mut sized = SizeFollow::default();
    assert_eq!(sized.look(Some(need), machine, true, at(0)), None);
    assert_eq!(sized.look(Some(need), machine, true, at(100)), None, "the user holds its edge");
}

#[test]
fn a_program_that_was_opened_gets_its_room_at_once_and_a_window_being_sized_waits() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let size = |w: i32| Size { w, h: 1080 };
    let mut follow = SizeFollow::default();
    assert_eq!(follow.look(Some(size(1920)), size(1920), false, at(0)), None);
    assert_eq!(follow.look(Some(size(2560)), size(1920), false, at(5000)), None);
    assert_eq!(follow.look(Some(size(2560)), size(1920), false, at(5100)), Some(size(2560)));
    // Another change so soon after is one of many.
    assert_eq!(follow.look(Some(size(3200)), size(2560), false, at(5500)), None);
    assert_eq!(follow.look(Some(size(3200)), size(2560), false, at(5700)), None);
    assert_eq!(follow.look(Some(size(3200)), size(2560), false, at(6000)), Some(size(3200)));
    let mut sized = SizeFollow::default();
    assert_eq!(sized.look(Some(size(2560)), size(1920), true, at(0)), None);
    assert_eq!(sized.look(Some(size(2560)), size(1920), true, at(200)), None, "the user holds its edge");
    assert_eq!(sized.look(Some(size(2560)), size(1920), true, at(500)), Some(size(2560)));
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

fn window(id: &str, at: Rect) -> Cell {
    Cell {
        id: id.into(),
        pid: 1,
        exe: "x.exe".into(),
        app: String::new(),
        name: String::new(),
        cls: "X".into(),
        title: id.into(),
        cell: at,
        frame: at,
        popup: false,
        parent: String::new(),
        owner: String::new(),
        rel: Point::default(),
        state: State::Shown,
        overflow: false,
        focus: false,
        caption: Caption { h: 32, buttons_w: 138 },
        resizable: true,
        corner: 0,
        maximized: 0,
    }
}

#[test]
fn a_dialog_is_kept_over_the_window_that_owns_it_when_that_one_is_hosted() {
    let program = window("1", rect(0, 0, 800, 600));
    let dialog = Cell { owner: "1".into(), ..window("2", rect(800, 0, 400, 300)) };
    let mut hosted = BTreeMap::from([("2".to_string(), false)]);
    assert_eq!(owner_window(&dialog, &hosted), None, "its owner has no host window yet");
    hosted.insert("1".into(), false);
    assert_eq!(owner_window(&dialog, &hosted), Some("1"));
    assert_eq!(owner_window(&program, &hosted), None, "nothing owns it");
    hosted.insert("1".into(), true);
    assert_eq!(owner_window(&dialog, &hosted), None, "a popup is no window to be kept over");
    let own = Cell { owner: "2".into(), ..window("2", rect(0, 0, 10, 10)) };
    assert_eq!(owner_window(&own, &hosted), None, "never over itself");
    let menu = Cell { owner: "1".into(), ..popup("3", "1", rect(0, 0, 10, 10)) };
    hosted.insert("1".into(), false);
    assert_eq!(owner_window(&menu, &hosted), None, "a popup hangs on its parent instead");
}

#[test]
fn a_window_that_opens_again_takes_back_the_dialogs_it_owns() {
    let mut rig = Rig::new();
    let dialog = Cell { owner: "1".into(), ..window("2", rect(800, 0, 400, 300)) };
    let other = window("3", rect(0, 600, 400, 300));
    rig.show(vec![window("1", rect(0, 0, 800, 600)), dialog, other]);
    assert_eq!(owned_windows("1", &rig.model, &rig.hosted), vec!["2".to_string()]);
    assert!(owned_windows("3", &rig.model, &rig.hosted).is_empty());
}

fn popup(id: &str, parent: &str, at: Rect) -> Cell {
    Cell { popup: true, parent: parent.into(), rel: Point { x: 10, y: 40 }, ..window(id, at) }
}

struct Rig {
    model: Model,
    seq: u64,
    hosted: BTreeMap<String, bool>,
}

impl Rig {
    fn new() -> Self {
        let mut model = Model::new();
        model.hello(&Hello { session: "one".into(), screen: Size { w: 1920, h: 1080 }, scale: 100 });
        Self { model, seq: 0, hosted: BTreeMap::new() }
    }

    fn show(&mut self, cells: Vec<Cell>) -> Vec<Step> {
        self.seq += 1;
        let layout = Layout { seq: self.seq, screen: Size { w: 1920, h: 1080 }, cells };
        let applied = self.model.layout(&layout);
        steps(&applied.changes, &self.model, &mut self.hosted)
    }
}

fn open(id: &str) -> Step {
    Step::Open(id.into())
}

fn close_of(id: &str) -> Step {
    Step::Close(id.into())
}

#[test]
fn a_window_opens_with_its_popup_after_it() {
    let mut rig = Rig::new();
    let steps = rig.show(vec![popup("p", "w", rect(5, 5, 50, 50)), window("w", rect(0, 0, 200, 100))]);
    assert_eq!(steps, vec![open("w"), open("p")]);
    assert_eq!(rig.hosted.get("w"), Some(&false));
    assert_eq!(rig.hosted.get("p"), Some(&true));
}

#[test]
fn a_popup_of_a_popup_is_hosted_against_the_popup() {
    let mut rig = Rig::new();
    let steps = rig.show(vec![
        window("w", rect(0, 0, 200, 100)),
        popup("m", "w", rect(5, 5, 50, 50)),
        popup("s", "m", rect(60, 5, 50, 50)),
    ]);
    assert_eq!(steps, vec![open("w"), open("m"), open("s")]);
}

#[test]
fn a_popup_whose_window_is_not_shown_is_not_either() {
    let mut rig = Rig::new();
    let covered = Cell { state: State::Covered, ..window("w", rect(0, 0, 200, 100)) };
    assert!(rig.show(vec![covered, popup("p", "w", rect(5, 5, 50, 50))]).is_empty());
}

#[test]
fn a_moved_cell_and_a_new_title_are_one_update() {
    let mut rig = Rig::new();
    rig.show(vec![window("w", rect(0, 0, 200, 100))]);
    let moved = Cell { title: "new".into(), ..window("w", rect(300, 0, 250, 100)) };
    let steps = rig.show(vec![moved]);
    let [Step::Update { id, what }] = &steps[..] else { panic!("{steps:?}") };
    assert_eq!(id, "w");
    assert!(what.cell && what.title && !what.state);
}

#[test]
fn a_minimized_window_is_kept_and_a_covered_one_goes() {
    let mut rig = Rig::new();
    rig.show(vec![window("w", rect(0, 0, 200, 100))]);
    let minimized = Cell { state: State::Minimized, ..window("w", rect(0, 0, 200, 100)) };
    let steps = rig.show(vec![minimized]);
    assert!(matches!(&steps[..], [Step::Update { what, .. }] if what.state));
    let covered = Cell { state: State::Covered, ..window("w", rect(0, 0, 200, 100)) };
    assert_eq!(rig.show(vec![covered.clone()]), vec![close_of("w")]);
    // And it is opened again when the overflow cell lets go of it.
    assert_eq!(rig.show(vec![window("w", rect(0, 0, 200, 100))]), vec![open("w")]);
}

#[test]
fn a_window_that_comes_back_brings_its_popups_that_waited() {
    let mut rig = Rig::new();
    let covered = Cell { state: State::Covered, ..window("w", rect(0, 0, 200, 100)) };
    rig.show(vec![covered, popup("p", "w", rect(5, 5, 50, 50))]);
    let steps = rig.show(vec![window("w", rect(0, 0, 200, 100)), popup("p", "w", rect(5, 5, 50, 50))]);
    assert_eq!(steps, vec![open("w"), open("p")]);
}

#[test]
fn a_window_covered_with_its_popup_up_brings_the_popup_back_when_shown_again() {
    let mut rig = Rig::new();
    let shown = || {
        vec![
            window("w", rect(0, 0, 200, 100)),
            popup("m", "w", rect(5, 5, 50, 50)),
            popup("s", "m", rect(60, 5, 50, 50)),
        ]
    };
    rig.show(shown());
    let covered = Cell { state: State::Covered, ..window("w", rect(0, 0, 200, 100)) };
    let steps =
        rig.show(vec![covered, popup("m", "w", rect(5, 5, 50, 50)), popup("s", "m", rect(60, 5, 50, 50))]);
    assert_eq!(steps, vec![close_of("w")]);
    assert!(rig.hosted.is_empty(), "{:?}", rig.hosted);
    assert_eq!(rig.show(shown()), vec![open("w"), open("m"), open("s")]);
}

#[test]
fn a_closed_popup_goes_before_its_window() {
    let mut rig = Rig::new();
    rig.show(vec![window("w", rect(0, 0, 200, 100)), popup("p", "w", rect(5, 5, 50, 50))]);
    assert_eq!(rig.show(vec![window("w", rect(0, 0, 200, 100))]), vec![close_of("p")]);
    assert_eq!(rig.show(vec![]), vec![close_of("w")]);
    assert!(rig.hosted.is_empty());
}

#[test]
fn a_restarted_helper_closes_everything_and_opens_its_own_even_under_an_old_id() {
    let mut rig = Rig::new();
    rig.show(vec![window("w", rect(0, 0, 200, 100))]);
    let changes =
        rig.model.hello(&Hello { session: "two".into(), screen: Size { w: 1920, h: 1080 }, scale: 100 });
    let mut steps = steps(&changes, &rig.model, &mut rig.hosted);
    let layout =
        Layout { seq: 1, screen: Size { w: 1920, h: 1080 }, cells: vec![window("w", rect(9, 9, 80, 80))] };
    let applied = rig.model.layout(&layout);
    steps.extend(super::steps(&applied.changes, &rig.model, &mut rig.hosted));
    // The old windows went with the restart, so nothing is closed one by one.
    assert_eq!(steps, vec![Step::Restart, open("w")]);
}

#[test]
fn the_guests_minimize_and_the_users_restore_follow_each_other() {
    let (presence, order) = follow_guest_state(Presence::Up, State::Minimized);
    assert_eq!((presence, order), (Presence::Minimizing, Order::Minimize));
    // The host window goes out of sight, then the user brings it back.
    let (presence, change) = follow_host_state(presence, false, true);
    assert_eq!((presence, change), (Presence::Minimized, HostChange::Nothing));
    let (presence, change) = follow_host_state(presence, true, false);
    assert_eq!((presence, change), (Presence::Up, HostChange::Restore));
    // The guest's state says shown after the restore: nothing more to do.
    assert_eq!(follow_guest_state(presence, State::Shown), (Presence::Up, Order::Nothing));
    // The guest's window came back by itself while the host's was minimized.
    let (presence, order) = follow_guest_state(Presence::Minimized, State::Shown);
    assert_eq!((presence, order), (Presence::Up, Order::Present));
}

#[test]
fn a_window_asked_to_minimize_that_is_not_active_still_counts_once_it_is_out_of_sight() {
    assert_eq!(
        follow_host_state(Presence::Minimizing, true, false),
        (Presence::Minimizing, HostChange::Nothing)
    );
    assert_eq!(
        follow_host_state(Presence::Minimizing, false, true),
        (Presence::Minimized, HostChange::Nothing)
    );
    assert_eq!(follow_host_state(Presence::Up, false, false), (Presence::Up, HostChange::Nothing));
}

#[test]
fn a_host_window_out_of_sight_never_changes_the_guests() {
    // A locked screen, another virtual desktop, a covered window or the user's minimize: the
    // compositor says the same for each, so the guest is told nothing.
    let (presence, change) = follow_host_state(Presence::Up, false, true);
    assert_eq!((presence, change), (Presence::Up, HostChange::Nothing));
    let (presence, change) = follow_host_state(presence, true, false);
    assert_eq!((presence, change), (Presence::Up, HostChange::Nothing));
}

#[test]
fn the_focus_is_sent_once_and_never_for_a_popup() {
    let w = window("w", rect(0, 0, 10, 10));
    assert_eq!(focus_request(None, &w), Some(Request::Focus { id: "w".into() }));
    assert_eq!(focus_request(Some("w"), &w), None);
    assert_eq!(focus_request(Some("other"), &w), Some(Request::Focus { id: "w".into() }));
    assert_eq!(focus_request(None, &popup("p", "w", rect(0, 0, 10, 10))), None);
}

#[test]
fn a_point_is_the_frames_origin_plus_the_point_and_a_cell_over_the_edge_adds_its_offset() {
    let screen = Size { w: 1920, h: 1080 };
    let menu = Cell { frame: rect(105, 113, 190, 280), ..window("m", rect(1000, 100, 190, 280)) };
    let at = point_for(&menu, Surface::shown(&menu, 1.0), Point::default(), 7.9, 31.2, screen);
    assert_eq!(at, Point { x: 112, y: 144 });
    let over = window("o", rect(-20, -10, 200, 100));
    let at = point_for(&over, Surface::shown(&over, 1.0), Point { x: 20, y: 10 }, 5.0, 5.0, screen);
    assert_eq!(at, Point { x: 5, y: 5 });
}

#[test]
fn the_tablet_lands_on_the_pixel_it_was_meant_for() {
    for (pixel, side) in [(0, 1920), (1, 1920), (959, 1920), (1919, 1920), (500, 1080), (1079, 1080)] {
        let value = tablet_value(pixel, side);
        assert_eq!((value as f64 * f64::from(side) / TABLET_RANGE as f64) as i32, pixel, "{pixel}/{side}");
        assert!(value <= TABLET_RANGE);
    }
}

#[test]
fn a_layout_from_the_fake_helper_opens_windows_and_a_request_reaches_it() {
    use guesthouse_app_core::app_windows::stand_in::FakeHelper;
    use guesthouse_app_core::app_windows::{Client, LinkConfig, Timing, Update};
    use std::time::{Duration, Instant};
    let helper = FakeHelper::start("tok");
    helper.with(|inner| {
        inner.layout.cells = vec![window("w", rect(0, 0, 200, 100)), popup("p", "w", rect(5, 5, 50, 50))];
    });
    let mut client = Client::start(LinkConfig {
        end: helper.end(),
        key: helper.key(),
        side: false,
        starter: None,
        timing: Timing::default(),
    });
    let mut hosted = BTreeMap::new();
    let mut found = Vec::new();
    let until = Instant::now() + Duration::from_secs(3);
    while found.len() < 2 && Instant::now() < until {
        for update in client.poll() {
            if let Update::Changes(changes) = update {
                found.extend(steps(&changes, client.model(), &mut hosted));
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let opened: Vec<_> = found.iter().filter(|step| matches!(step, Step::Open(_))).cloned().collect();
    assert_eq!(opened, vec![open("w"), open("p")]);
    let cell = client.model().get("w").unwrap().clone();
    let request = focus_request(None, &cell).unwrap();
    client.request(request);
    assert!(helper.wait_until(|inner| inner.requests.iter().any(|r| r["t"] == "focus" && r["id"] == "w")));
}
