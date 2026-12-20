//! USB relay plans use a generic layout when an exact profile is missing or ambiguous.
use super::{App, Scratch, State, TabId, UiAction, act, app_with, area, devices, machines, note, plug};
use guesthouse_app_core::usb::models::{Capabilities, Gamepad};

fn models(context: &guesthouse_app_core::context::Context, pad: Gamepad) -> Capabilities {
    let folder = context.processes.join("41");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("stat"), "41 (qemu) S 1 41 41 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 171 1 2")
        .unwrap();
    Capabilities {
        process: guesthouse_app_core::process_stat::Seen::now(context, 41).unwrap(),
        attach: true,
        camera: true,
        microphone: true,
        gamepad: Some(pad),
    }
}

#[test]
fn usb_streams_choose_only_supported_roles_and_unique_plugin_layouts() {
    use crate::actions::devices::usb::{Member, UsbFacts, stream};
    use guesthouse_app_core::plugins::provider::Offer;
    use guesthouse_app_core::usb::{UsbFunction, usb_devices};
    use guesthouse_plugins_core::Manifest;
    let scratch = Scratch::new();
    let mut context = guesthouse_app_core::testing::scratch_context(&scratch);
    context.usb_devices = scratch.path("usb");
    plug(&context.usb_devices, "1-1", (1, 1), "Private label", "03");
    let mut device = usb_devices(&context).pop().unwrap();
    device.functions = vec![UsbFunction::Gamepad];
    let mut facts = UsbFacts {
        machine: "test".into(),
        models: Some(models(&context, Gamepad::Xusb)),
        running: true,
        checked: true,
        devices: vec![device.clone()],
        ..Default::default()
    };
    let group = [Member { device: device.clone(), function: Some(UsbFunction::Gamepad) }];
    let plan =
        |f: &UsbFacts| serde_json::from_str::<serde_json::Value>(&stream::plan(f, &group).unwrap()).unwrap();
    let generic = plan(&facts);
    assert!(generic["items"][0]["layout"].is_null());
    assert!(!generic.to_string().contains("Private label"));
    let mut profiles =
        Manifest::parse(include_str!("../../../../../plugins/usb-profile-example/plugin.toml"))
            .unwrap()
            .usb_profiles;
    let slot = profiles.iter_mut().flat_map(|p| &mut p.slots).find(|s| s.layout.is_some()).unwrap();
    slot.model = Some("abcd:0001".into());
    let offer = Offer { generation: "one".into(), profiles, active: None, busy: vec![], ended: None };
    facts.providers.insert("one".into(), offer.clone());
    assert_eq!(plan(&facts)["items"][0]["layout"]["face"][0], 304);
    assert_eq!(generic["items"][0]["kind"], "pad");
    facts.models = None;
    assert!(stream::plan(&facts, &group).is_none());
    assert!(facts.can_attach());
    facts.models = Some(Capabilities { gamepad: None, ..models(&context, Gamepad::Hid) });
    assert!(stream::plan(&facts, &group).is_none());
    facts.models.as_mut().unwrap().gamepad = Some(Gamepad::Hid);
    assert_eq!(plan(&facts)["items"][0]["kind"], "hid-pad");
    assert_eq!(plan(&facts)["items"][0]["layout"]["face"][0], 304);
    facts.models.as_mut().unwrap().gamepad = Some(Gamepad::Xusb);
    facts.providers.insert("two".into(), offer);
    assert_eq!(plan(&facts), generic);
    assert!(stream::plan(&facts, &[Member { device: device.clone(), function: None }]).is_none());
    facts.attached.insert(device.qemu_id());
    assert!(stream::plan(&facts, &group).is_none());
}

#[test]
fn windows_and_macos_use_the_same_usb_controls() {
    use crate::actions::devices::usb::UsbFacts;
    use guesthouse_app_core::machine::Kind;
    use guesthouse_app_core::usb::alias::Alias;
    use guesthouse_app_core::usb::{UsbFunction, usb_devices};

    // Compare visible labels, button order and availability through real UI actions.
    // Only the private relay configuration should select a different controller.
    let exercise = |macos: bool| {
        let scratch = Scratch::new();
        let mut vms = machines(&scratch);
        if macos {
            vms[0].kind = Kind::Plain;
            vms[0].opencore = "/boot".into();
        }
        let mut app = app_with(&scratch, vms);
        let mut ctx = (*app.context).clone();
        ctx.usb_devices = scratch.path("usb");
        plug(&ctx.usb_devices, "1-1", (1, 1), "Camera", "0e");
        plug(&ctx.usb_devices, "1-2", (1, 2), "Controller", "03");
        let mut inputs = usb_devices(&ctx);
        inputs.sort_by_key(|d| d.address);
        inputs[0].functions = vec![UsbFunction::Camera, UsbFunction::Microphone];
        inputs[1].functions = vec![UsbFunction::Gamepad];
        let caps = models(&ctx, if macos { Gamepad::Hid } else { Gamepad::Xusb });
        // The test relay only consumes the app control pipe. No USB or QMP access.
        let relay = scratch.write("program/usb-streams/relay.py", "import sys\nsys.stdin.read()\n");
        assert_eq!(ctx.paths.binary("usb-streams/relay.py"), relay);
        app.context = std::sync::Arc::new(ctx);
        act(&mut app, UiAction::SelectTab(TabId::Hardware));
        let entry = app.entry_mut("w11").unwrap();
        assert_eq!(entry.machine.macos(), macos);
        entry.status.state = State::Running;
        entry.status.qemu = Some(caps.process);
        entry.status.slot = Some(0);
        app.areas.devices.usb.facts = Some(UsbFacts {
            machine: "w11".into(),
            running: true,
            checked: true,
            models: Some(caps),
            labels: [(inputs[0].qemu_id(), Alias { text: "Desk".into(), persistent: false })].into(),
            devices: inputs.clone(),
            ..Default::default()
        });
        let row = |app: &App, id: &str| note(&area(app, 0).usb.unwrap(), id).unwrap();
        let mut states = Vec::new();
        let mut click = |app: &mut App, id: &str, label: &str| {
            let current = row(app, id);
            states.push((
                current.title,
                current.subtitle,
                current.info,
                current.buttons.iter().map(|b| (b.label.clone(), b.enabled)).collect::<Vec<_>>(),
            ));
            let button = current.buttons.iter().find(|b| b.label == label).unwrap();
            assert!(button.enabled);
            act(app, devices(button.action.clone()));
        };
        let camera = "usb-usb-1-1";
        let desk = row(&app, camera);
        assert_eq!(desk.title, "Desk");
        assert!(desk.subtitle.starts_with("abcd:0001"));
        click(&mut app, camera, "Read only");
        let role = |i: usize, name: &str| format!("usb-role-{}-{name}", inputs[i].instance.unwrap());
        click(&mut app, &role(0, "Camera"), "Add");
        click(&mut app, &role(0, "Microphone"), "Add");
        click(&mut app, &role(0, "Microphone"), "Remove");
        assert_eq!(row(&app, "usb-group").subtitle, "Camera · Desk");
        click(&mut app, "usb-group", "Clear");
        assert!(app.areas.devices.usb.group.is_empty());
        click(&mut app, &role(0, "Camera"), "Add");
        click(&mut app, &role(0, "Microphone"), "Add");
        click(&mut app, "usb-usb-1-2", "Read only");
        click(&mut app, &role(1, "Gamepad"), "Add");
        click(&mut app, "usb-usb-1-2", "Close");
        for missing in [None, Some(Capabilities { gamepad: None, ..caps })] {
            app.areas.devices.usb.facts.as_mut().unwrap().models = missing;
            let local = row(&app, "usb-group");
            assert_eq!(local.buttons.len(), 1);
            assert_eq!(local.buttons[0].label, "Clear");
            assert!(row(&app, camera).buttons[1].enabled);
        }
        app.areas.devices.usb.facts.as_mut().unwrap().models = Some(caps);
        click(&mut app, "usb-group", "Stream to VM");
        assert!(app.areas.devices.usb.stream.is_some());
        assert!(!row(&app, camera).buttons[1].enabled);
        click(&mut app, "usb-stream", "Stop stream");
        assert!(app.areas.devices.usb.stream.is_none());
        assert!(row(&app, camera).buttons[1].enabled);
        app.areas.devices.usb.facts.as_mut().unwrap().attached.insert(inputs[0].qemu_id());
        let attached = row(&app, camera);
        assert_eq!(attached.buttons.len(), 1);
        assert_eq!(attached.buttons[0].label, "Detach");
        assert!(attached.buttons[0].enabled);
        states
    };
    assert_eq!(exercise(false), exercise(true));
}
