//! The opt-in microphone switch inside the Windows Sound card.

use super::{DevicesAction, DevicesSwitch};
use super::{Scratch, State, act, app_with, area, devices, load, machines, run_jobs, switch};

#[test]
fn microphone_is_off_by_default_and_requires_vm_off_and_sound_on() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    assert!(area(&app, 1).sound.is_none(), "Ubuntu has no Sound card");
    let key = DevicesSwitch::Microphone;
    assert_eq!(switch(&area(&app, 0).sound.unwrap(), key), Some((false, true)));

    app.entry_mut("w11").unwrap().status.state = State::Running;
    assert_eq!(switch(&area(&app, 0).sound.unwrap(), key), Some((false, false)));
    act(&mut app, devices(DevicesAction::Toggle(key)));
    assert!(app.jobs.whats().is_empty(), "ignored while running");

    app.entry_mut("w11").unwrap().status.state = State::Off;
    act(&mut app, devices(DevicesAction::Toggle(key)));
    run_jobs(&mut app);
    assert!(load(&app.context, "w11").unwrap().microphone);
    assert_eq!(switch(&area(&app, 0).sound.unwrap(), key), Some((true, true)));

    act(&mut app, devices(DevicesAction::Toggle(DevicesSwitch::Sound)));
    run_jobs(&mut app);
    assert_eq!(switch(&area(&app, 0).sound.unwrap(), key), Some((false, false)));
    act(&mut app, devices(DevicesAction::Toggle(key)));
    assert!(app.jobs.whats().is_empty(), "ignored while sound is off");
}
