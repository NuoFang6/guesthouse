//! The automatic RAM switch: the stepper it greys out and the manual amount it keeps.

use super::{DevicesAction, DevicesFacts, DevicesStepper, DevicesSwitch};
use super::{Scratch, State, act, app_with, area, devices, load, machines, run_jobs, stepper, switch};

#[test]
fn automatic_ram_disables_the_stepper_and_restores_the_saved_amount() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let key = DevicesSwitch::AutomaticRam;
    let toggle = || devices(DevicesAction::Toggle(key));
    let manual = app.entry("w11").unwrap().machine.ram_gib;
    assert_eq!(switch(&area(&app, 0).processor.unwrap(), key), Some((false, true)));
    assert_eq!(switch(&area(&app, 1).processor.unwrap(), key), None);
    act(&mut app, toggle());
    run_jobs(&mut app);
    assert!(load(&app.context, "w11").unwrap().uses_startup_ram());
    app.areas.devices.facts = Some(DevicesFacts::unknown("w11"));
    let figures = area(&app, 0).processor.unwrap();
    let ram = stepper(&figures, DevicesStepper::Ram);
    assert_eq!(ram.value, "Auto");
    assert_eq!(ram.subtitle, format!("Manual setting saved at {manual} GiB"));
    assert!(!ram.can_more && !ram.can_less);
    act(&mut app, devices(DevicesAction::Step(DevicesStepper::Ram, -1)));
    assert!(app.jobs.whats().is_empty());
    app.entry_mut("w11").unwrap().status.state = State::Running;
    app.areas.devices.facts.as_mut().unwrap().ram_this_run = Some("7 GiB at startup".to_owned());
    let running = area(&app, 0).processor.unwrap();
    assert_eq!(stepper(&running, DevicesStepper::Ram).subtitle, "7 GiB at startup");
    assert_eq!(switch(&running, key), Some((true, false)));
    act(&mut app, toggle());
    assert!(app.jobs.whats().is_empty());
    app.entry_mut("w11").unwrap().status.state = State::Off;
    act(&mut app, toggle());
    run_jobs(&mut app);
    let saved = load(&app.context, "w11").unwrap();
    assert!(!saved.automatic_ram);
    assert_eq!(saved.ram_gib, manual);
}
