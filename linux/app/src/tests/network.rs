//! The Network area: what each kind of machine has, and each control from the window to the file.

use super::{act, app_with, machines, run_jobs};
use crate::actions::network::facts::Facts;
use guesthouse_app_core::machine::load;
use guesthouse_app_core::network::{Forward, Mode, Protocol};
use guesthouse_app_core::remote_access::Access;
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::areas::network::{NetworkAction, NetworkField};
use guesthouse_ui::{TextFieldId, UiAction};

fn network(action: NetworkAction) -> UiAction {
    UiAction::Network(action)
}

fn type_in(field: NetworkField, value: &str) -> UiAction {
    UiAction::TextChanged { field: TextFieldId::Network(field), value: value.to_owned() }
}

/// What the host would have said of w11, as the facts job reads it.
fn facts_for(app: &mut crate::app::App, id: &str) {
    let machine = app.entry(id).unwrap().machine.clone();
    let facts = Facts {
        bridge: machine.bridge.clone(),
        mode: Some(machine.network_mode),
        interfaces: vec!["enp5s0".into(), "wg0".into()],
        passt: true,
        access: Access { remote_desktop: Some(true), ssh: None },
        ..Facts::default()
    };
    app.areas.network.facts.insert(id.to_owned(), facts);
}

#[test]
fn windows_has_every_group_and_ubuntu_only_mcp() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    facts_for(&mut app, "w11");
    let model = crate::view_model::build(&app);
    let w11 = &model.machines[0].areas.network;
    assert!(
        w11.network.is_some() && w11.forwards.is_some() && w11.sharing.is_some() && w11.advanced.is_some()
    );
    let access = w11.remote_access.as_ref().expect("Remote Access, once the host has said");
    assert_eq!((access.rows[0].on, access.rows[0].note.as_str()), (true, "On guest port 3389"));
    assert_eq!(access.rows[1].note, "Windows keeps what it has");
    assert!(w11.remote_view.is_some() && w11.mcp.is_some());
    let through = w11.network.as_ref().unwrap().through.clone().expect("NAT holds to an interface");
    assert_eq!(through.names, ["Any", "enp5s0", "wg0"]);
    // Ubuntu's network is fixed, with its SSH port forwarded; it has clipboard sharing and MCP.
    let ubuntu = &model.machines[1].areas.network;
    assert!(ubuntu.network.is_none() && ubuntu.forwards.is_none() && ubuntu.advanced.is_none());
    let sharing = ubuntu.sharing.as_ref().expect("Ubuntu shares its clipboard");
    assert!(sharing.clipboard.is_some() && sharing.drag_files.is_none() && sharing.folder.is_empty());
    assert!(ubuntu.remote_access.is_none() && ubuntu.remote_view.is_none() && ubuntu.mcp.is_some());
}

#[test]
fn the_mode_and_the_interface_are_saved_to_the_file() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    facts_for(&mut app, "w11");
    act(&mut app, network(NetworkAction::ChooseThrough(2)));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().only_through, "wg0");
    // Held to one interface, the DNS row shows, and the NAT engine is always on.
    let model = crate::view_model::build(&app);
    let area = &model.machines[0].areas.network;
    assert!(area.network.as_ref().unwrap().dns.is_some());
    assert!(
        area.advanced.as_ref().unwrap().passt.as_ref().is_some_and(|passt| passt.on && !passt.can_toggle)
    );
    act(&mut app, network(NetworkAction::ChooseMode(2)));
    run_jobs(&mut app);
    let saved = load(&app.context, "w11").unwrap();
    // Bridged gets an address of its own.
    assert_eq!(saved.network_mode, Mode::Bridged);
    assert!(!saved.mac.is_empty());
    assert!(
        crate::view_model::build(&app).machines[0].areas.network.network.as_ref().unwrap().bridge.is_some()
    );
}

#[test]
fn a_typed_value_is_saved_on_apply_and_a_bad_one_refused() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = act(&mut app, type_in(NetworkField::Mac, "52:54:00:aa:bb:cc"));
    let mac = &model.machines[0].areas.network.advanced.as_ref().unwrap().mac;
    assert!(mac.changed());
    act(&mut app, network(NetworkAction::Apply(NetworkField::Mac)));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().mac, "52:54:00:aa:bb:cc");
    act(&mut app, type_in(NetworkField::Mac, "not an address"));
    act(&mut app, network(NetworkAction::Apply(NetworkField::Mac)));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().mac, "52:54:00:aa:bb:cc");
    assert!(app.toast.as_ref().is_some_and(|toast| toast.bad));
}

#[test]
fn a_forward_is_added_checked_and_removed() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, network(NetworkAction::StartAddingForward));
    act(&mut app, type_in(NetworkField::ForwardHost, "2222"));
    let model = act(&mut app, type_in(NetworkField::ForwardGuest, "x"));
    let adding = model.machines[0].areas.network.forwards.as_ref().unwrap().adding.clone().unwrap();
    assert!(!adding.can_add && adding.message.starts_with("Ports must be whole numbers"));
    let model = act(&mut app, type_in(NetworkField::ForwardGuest, "22"));
    assert!(model.machines[0].areas.network.forwards.as_ref().unwrap().adding.as_ref().unwrap().can_add);
    act(&mut app, network(NetworkAction::AddForward));
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().forwards, [Forward::new(Protocol::Tcp, 2222, 22)]);
    let model = crate::view_model::build(&app);
    let forwards = model.machines[0].areas.network.forwards.clone().unwrap();
    assert!(forwards.adding.is_none());
    assert_eq!(forwards.rows[0].1, "127.0.0.1:2222 reaches guest port 22");
    act(&mut app, network(NetworkAction::RemoveForward(0)));
    run_jobs(&mut app);
    assert!(load(&app.context, "w11").unwrap().forwards.is_empty());
}

#[test]
fn a_forward_another_running_machine_has_is_refused_as_it_is_typed() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    act(&mut app, network(NetworkAction::StartAddingForward));
    let mut ubuntu = app.entry("ubuntu").unwrap().machine.clone();
    ubuntu.forwards.push(Forward::new(Protocol::Tcp, 2222, 22));
    let facts = app.areas.network.facts.entry("w11".into()).or_default();
    facts.beside = Some((vec![ubuntu], 1024));
    act(&mut app, type_in(NetworkField::ForwardHost, "2222"));
    let model = act(&mut app, type_in(NetworkField::ForwardGuest, "22"));
    let adding = model.machines[0].areas.network.forwards.as_ref().unwrap().adding.clone().unwrap();
    assert!(!adding.can_add);
    assert_eq!(adding.message, "TCP port 2222 is in use by Ubuntu, which is running.");
    let model = act(&mut app, type_in(NetworkField::ForwardHost, "80"));
    let adding = model.machines[0].areas.network.forwards.as_ref().unwrap().adding.clone().unwrap();
    assert!(!adding.can_add && adding.message.starts_with("Ports below 1024 need root"));
}

#[test]
fn the_sharing_and_mcp_switches_are_saved() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let before = load(&app.context, "w11").unwrap();
    act(&mut app, network(NetworkAction::ToggleClipboard));
    act(&mut app, network(NetworkAction::ToggleMcp));
    run_jobs(&mut app);
    let after = load(&app.context, "w11").unwrap();
    assert_eq!((after.clipboard, after.allow_mcp), (!before.clipboard, !before.allow_mcp));
    let folder = scratch.path("shared");
    std::fs::create_dir_all(&folder).unwrap();
    crate::actions::network::chosen(
        &mut app,
        crate::actions::network::PathFor::Folder("w11".into()),
        vec![folder.clone()],
    );
    run_jobs(&mut app);
    assert_eq!(load(&app.context, "w11").unwrap().share, folder.display().to_string());
    let model = crate::view_model::build(&app);
    assert!(model.machines[0].areas.network.sharing.as_ref().unwrap().has_folder);
}

#[test]
fn the_looks_start_with_the_ticks_while_the_window_is_open() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.window.open = true;
    app.tab = guesthouse_ui::TabId::Sharing;
    crate::actions::network::tick(&mut app);
    crate::actions::network::tick(&mut app);
    let whats = app.jobs.whats();
    assert!(whats.contains(&"network facts w11".to_owned()), "{whats:?}");
    assert!(whats.contains(&"remote view w11".to_owned()), "{whats:?}");
    run_jobs(&mut app);
    let model = crate::view_model::build(&app);
    // No remoteman in the scratch store: the switch is off and says so.
    let view = model.machines[0].areas.network.remote_view.clone().unwrap();
    assert!(!view.allowed && view.devices.is_none());
}

#[test]
fn reading_the_facts_makes_no_file_in_the_machine_s_folder() {
    let scratch = Scratch::new();
    let app = app_with(&scratch, machines(&scratch));
    let machine = app.entry("w11").unwrap().machine.clone();
    let key = machine.share_key_file(&app.context);
    assert!(!key.exists());
    let facts = crate::actions::network::facts::read(&app.context, &machine, false, false);
    assert!(!key.exists(), "a job that runs by itself wrote the share's key");
    assert_eq!(facts.share_address, None);
    // Once the key is there (a folder was chosen, or the machine started), its address is read.
    guesthouse_app_core::agent::share_key(&app.context, &machine).unwrap();
    let facts = crate::actions::network::facts::read(&app.context, &machine, false, false);
    assert!(facts.share_address.is_some());
}

#[test]
fn a_chooser_that_cannot_open_says_why_and_lets_go_of_the_request() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let model = act(&mut app, network(NetworkAction::ChooseFolder));
    let id = model.path_request.expect("a chooser is asked for").id;
    let model = act(&mut app, UiAction::PathsFailed { id, why: "No file chooser here.".into() });
    assert!(model.path_request.is_none());
    assert_eq!(model.toast.map(|toast| toast.message).as_deref(), Some("No file chooser here."));
}
