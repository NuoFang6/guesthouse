use super::{
    App, DevicesAction, DevicesRow, Message, Scratch, State, TabId, UiAction, act, app_with, area, devices,
    machines, note, plug, run_jobs,
};

#[test]
fn windows_driver_advice_is_local_uses_the_existing_button_and_expires() {
    use crate::actions::devices::usb::{Member, driver};
    use guesthouse_app_core::plugins::provider::Offer;
    use guesthouse_app_core::process_stat::Seen;
    use guesthouse_plugins_core::Manifest;
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let mut ctx = (*app.context).clone();
    ctx.usb_devices = scratch.path("usb");
    ctx.usb_nodes = scratch.path("nodes");
    plug(&ctx.usb_devices, "1-1", (1, 1), "Unknown device", "ff");
    let folder = ctx.processes.join("41");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("stat"), "41 (qemu) S 1 41 41 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 171 1 2")
        .unwrap();
    let qemu = Seen::now(&ctx, 41).unwrap();
    app.context = std::sync::Arc::new(ctx);
    act(&mut app, UiAction::SelectTab(TabId::Hardware));
    app.update(Message::Tick);
    run_jobs(&mut app);
    let target = app.entry_mut("w11").unwrap();
    target.status.state = State::Running;
    target.status.qemu = Some(qemu);
    let row = |app: &App| note(&area(app, 0).usb.unwrap(), "usb-usb-1-1").unwrap();
    let profile = Manifest::parse(include_str!("../../../../../plugins/usb-profile-example/plugin.toml"))
        .unwrap()
        .usb_profiles
        .into_iter()
        .find(|p| p.windows_driver)
        .unwrap();
    let offer =
        Offer { generation: "one".into(), profiles: vec![profile], active: None, busy: vec![], ended: None };
    let state = &mut app.areas.devices.usb;
    let facts = state.facts.as_mut().unwrap();
    facts.running = true;
    let dev = facts.devices[0].clone();
    facts.providers.insert("example".into(), offer.clone());
    assert!(facts.choices(&[Member { device: dev.clone(), function: None }]).is_empty());
    assert_eq!(row(&app).buttons[1].label, "Attach");
    assert!(!row(&app).subtitle.contains("Example label printer"));
    assert!(row(&app).info.is_empty());
    act(&mut app, devices(DevicesAction::UsbInfo(dev.qemu_id())));
    let shown = row(&app);
    assert!(shown.subtitle.starts_with("abcd:0001"));
    assert_eq!(shown.buttons.len(), 2);
    assert_eq!(shown.buttons[1].label, "Attach");
    assert!(shown.buttons[1].enabled);
    assert!(shown.subtitle.contains("Example label printer"));
    assert!(shown.subtitle.contains("Attach to use a Windows driver"));
    assert!(shown.subtitle.contains("Setup instructions"));
    assert!(shown.info.starts_with("Setup instructions from example"));
    assert!(shown.info.contains("Printers & scanners"));
    assert!(!shown.subtitle.contains("Driver installer included"));
    let action = shown.buttons[1].action.clone();
    let provider = |app: &mut App, text: Option<&str>, installer: Option<&str>| {
        let facts = app.areas.devices.usb.facts.as_mut().unwrap();
        let profile = &mut facts.providers.get_mut("example").unwrap().profiles[0];
        profile.setup_instructions = text.map(String::from);
        profile.driver_installer = installer.map(String::from);
    };
    let text = offer.profiles[0].setup_instructions.as_deref();
    provider(&mut app, text, Some("bin/setup.exe"));
    let bundled = row(&app);
    assert_eq!(bundled.buttons.len(), 2);
    assert!(bundled.subtitle.contains("Driver installer included"));
    assert!(bundled.info.contains("Printers & scanners"));
    assert!(bundled.info.contains("bin/setup.exe"));
    assert!(bundled.info.contains("Attach does not run it"));
    act(&mut app, devices(action.clone()));
    assert!(app.areas.devices.question.is_none());
    act(&mut app, devices(bundled.buttons[1].action.clone()));
    assert!(app.areas.devices.question.is_some());
    provider(&mut app, None, Some("bin/setup.exe"));
    act(&mut app, devices(DevicesAction::Answer(true)));
    assert!(app.areas.devices.question.is_none());
    assert!(!app.jobs.whats().iter().any(|name| name.starts_with("attach usb")));
    assert!(!row(&app).subtitle.contains("Setup instructions"));
    assert!(row(&app).info.contains("bin/setup.exe"));
    provider(&mut app, None, None);
    assert!(row(&app).info.is_empty());
    assert!(row(&app).subtitle.contains("Attach to use a Windows driver"));
    provider(&mut app, text, None);
    let entry = app.current().unwrap();
    let other = &app.machines[1].machine;
    assert!(driver::for_editor(other, &entry.status, &app.areas.devices.usb).is_none());
    let mut off = entry.status.clone();
    off.state = State::Off;
    assert!(driver::for_editor(&entry.machine, &off, &app.areas.devices.usb).is_none());
    act(&mut app, devices(action.clone()));
    assert!(area(&app, 0).usb.unwrap().rows.iter().any(|r| matches!(r,DevicesRow::Question(q)
        if q.body.contains("Example label printer") && q.body.contains("abcd:0001"))));
    act(&mut app, devices(DevicesAction::Answer(false)));
    assert!(app.areas.devices.question.is_none());
    act(&mut app, devices(action.clone()));
    let facts = app.areas.devices.usb.facts.as_mut().unwrap();
    facts.providers.get_mut("example").unwrap().generation = "two".into();
    act(&mut app, devices(DevicesAction::Answer(true)));
    act(&mut app, devices(action));
    assert!(app.areas.devices.question.is_none());
    assert!(!app.jobs.whats().iter().any(|name| name.starts_with("attach usb")));
    let current = row(&app).buttons[1].action.clone();
    act(&mut app, devices(current));
    act(&mut app, devices(DevicesAction::Answer(true)));
    assert!(matches!(
        app.areas.devices.question.as_ref().unwrap().1,
        crate::actions::devices::Asked::RootStep { .. }
    ));
    act(&mut app, devices(DevicesAction::Answer(false)));
    app.areas.devices.usb.facts.as_mut().unwrap().providers.insert("ambiguous".into(), offer);
    assert_eq!(row(&app).buttons[1].label, "Attach");
    assert!(!row(&app).subtitle.contains("Example label printer"));
    assert!(row(&app).info.is_empty());
    let facts = app.areas.devices.usb.facts.as_mut().unwrap();
    facts.providers.remove("ambiguous");
    facts.checked = false;
    assert_eq!(row(&app).buttons[1].label, "Attach");
    assert!(!row(&app).subtitle.contains("Example label printer"));
    assert!(row(&app).info.is_empty());
    let facts = app.areas.devices.usb.facts.as_mut().unwrap();
    facts.checked = true;
    facts.providers.get_mut("example").unwrap().busy = vec![dev.qemu_id()];
    assert_eq!(row(&app).buttons[1].label, "Attach");
    assert!(!row(&app).subtitle.contains("Example label printer"));
    assert!(row(&app).info.is_empty());
    let facts = app.areas.devices.usb.facts.as_mut().unwrap();
    facts.providers.get_mut("example").unwrap().busy.clear();
    facts.devices[0].instance = Some(dev.instance.unwrap() + 1);
    assert_eq!(row(&app).buttons[1].label, "Attach");
    assert!(!row(&app).subtitle.contains("Example label printer"));
    assert!(row(&app).info.is_empty());
}
