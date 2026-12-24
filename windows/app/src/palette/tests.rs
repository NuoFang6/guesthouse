//! Exactly which entries the palette offers in each state, and in what order a query finds them.

use super::*;
use guesthouse_control::{Card, NetworkMode, VmmBackend};
use std::path::PathBuf;

fn machine(name: &str, system: System, state: State) -> Machine {
    Machine {
        name: name.to_owned(),
        system,
        desktop: (system == System::Linux).then_some(guesthouse_control::Desktop::Gnome),
        state,
        set_up: true,
        memory_mb: 8192,
        processors: 4,
        card: None,
        chosen_card: Card::Default,
        nvapi_wrapper: true,
        tpm: true,
        network: true,
        shares: Vec::new(),
        network_mode: NetworkMode::Shared,
        forwards: Vec::new(),
        nested_virtualization: false,
        camera: false,
        vmm_backend: VmmBackend::HyperV,
        ssh_port: None,
        size_gb: None,
        folder: PathBuf::new(),
        problem: None,
        snapshots: Vec::new(),
        working: None,
        address: None,
        remote_view: false,
        remote_port: None,
        checked_address: None,
        console_pipe: None,
        drive: None,
        needs_owner: false,
        allow_mcp: false,
    }
}

fn machines() -> Vec<Machine> {
    vec![
        machine("gaming", System::Windows, State::Running),
        machine("media", System::Windows, State::Off),
        machine("build-box", System::Linux, State::Starting),
        machine("office", System::Windows, State::Installing),
    ]
}

fn everyone(_: &Machine) -> bool {
    true
}

fn keys(list: &[Entry]) -> Vec<&str> {
    list.iter().map(|entry| entry.key.as_str()).collect()
}

fn offered(here: Here, machines: Option<&[Machine]>, can_look: bool) -> Vec<Entry> {
    entries(&Now { here, machines, addressed: &everyone, can_look, machine_bar: true })
}

#[test]
fn on_a_running_machines_page_its_own_actions_come_first_then_the_others_then_the_apps() {
    let machines = machines();
    let list = offered(Here::Machine("gaming".into(), Section::Overview), Some(&machines), true);
    assert_eq!(
        keys(&list),
        [
            "screen:gaming",
            "stop:gaming",
            "section Sharing:gaming",
            "section Hardware:gaming",
            "section Network:gaming",
            "section Storage:gaming",
            "go:media",
            "start:media",
            "go:build-box",
            "stop:build-box",
            "go:office",
            "all",
            "new",
            "settings",
            "bar",
            "report",
            "look",
        ]
    );
    // What each does is the messages the buttons send: another machine's goes to its page first.
    let step = |key: &str| list.iter().find(|entry| entry.key == key).unwrap().steps.clone();
    assert_eq!(step("stop:gaming"), [Step::Stop]);
    assert_eq!(step("start:media"), [Step::Open("media".into()), Step::Start]);
    assert_eq!(step("section Network:gaming"), [Step::Section(Section::Network)]);
    assert_eq!(step("look"), [Step::Settings, Step::Look]);
    assert_eq!(list[0].group.heading(), "gaming · Running");
    assert_eq!(list[1].spoken(), "Shut Down, asks its guest, gaming");
    assert_eq!(list[7].spoken(), "Start media, boots it");
}

#[test]
fn a_screen_on_the_own_vmm_is_there_for_as_long_as_the_machine_runs() {
    for system in [System::Windows, System::Linux] {
        // A server without a desktop, not set up yet, and with no address.
        let it = |state, vmm_backend| Machine {
            set_up: false,
            desktop: None,
            vmm_backend,
            ..machine("new", system, state)
        };
        for state in [State::Running, State::Paused, State::Stopping, State::StoppingStalled] {
            assert!(can_open_screen(&it(state, VmmBackend::Native), false), "{system:?} {state:?}");
            assert!(!can_open_screen(&it(state, VmmBackend::HyperV), false), "{system:?} {state:?}");
        }
        for state in [State::Off, State::Starting, State::Installing, State::Failed] {
            assert!(!can_open_screen(&it(state, VmmBackend::Native), true), "{system:?} {state:?}");
        }
        let nobodys = Machine { needs_owner: true, ..it(State::Running, VmmBackend::Native) };
        assert!(!can_open_screen(&nobodys, true));
    }
}

#[test]
fn only_what_can_be_done_now_is_offered() {
    let mut machines = machines();
    // Off: Start and no Shut Down; running: Shut Down and no Start; stopping: its screen and neither,
    // as Force Stop isn't offered.
    machines[0].state = State::Stopping;
    machines[1].working = Some("Taking a snapshot".into());
    let list = offered(Here::Elsewhere, Some(&machines), false);
    assert_eq!(
        keys(&list),
        [
            "go:gaming",
            "screen:gaming",
            "go:media",
            "go:build-box",
            "stop:build-box",
            "go:office",
            "all",
            "new",
            "settings",
            "bar",
            "report"
        ]
    );
    for entry in &list {
        assert!(!entry.name.contains("Delete") && !entry.name.contains("Stop"), "{}", entry.name);
    }
    // A Windows guest's screen needs it running, set up, and an address; an Ubuntu guest's, which only
    // Guesthouse's viewer shows, no address.
    machines[0].state = State::Running;
    machines[0].set_up = false;
    let nowhere = |_: &Machine| false;
    let list = offered(Here::Elsewhere, Some(&machines), false);
    assert!(!keys(&list).contains(&"screen:gaming"), "not set up");
    machines[0].set_up = true;
    let list = entries(&Now {
        here: Here::Elsewhere,
        machines: Some(&machines),
        addressed: &nowhere,
        can_look: false,
        machine_bar: true,
    });
    assert!(!keys(&list).contains(&"screen:gaming"), "no address");
    let mut ubuntu = machine("u", System::Linux, State::Running);
    ubuntu.address = Some("172.24.80.31".into());
    let list =
        offered(Here::Machine("u".into(), Section::Hardware), Some(std::slice::from_ref(&ubuntu)), false);
    assert_eq!(
        keys(&list),
        [
            "screen:u",
            "stop:u",
            "section Overview:u",
            "section Sharing:u",
            "section Network:u",
            "section Storage:u",
            "all",
            "new",
            "settings",
            "bar",
            "report"
        ],
        "an Ubuntu guest has a screen, and every tab a Windows guest has"
    );
    // A failed machine starts again, as its button does.
    let failed = [machine("f", System::Windows, State::Failed)];
    assert!(keys(&offered(Here::Elsewhere, Some(&failed), false)).contains(&"start:f"));
}

#[test]
fn with_the_service_away_only_the_apps_own_are_offered() {
    assert_eq!(keys(&offered(Here::Elsewhere, None, true)), ["settings", "report", "look"]);
    assert_eq!(keys(&offered(Here::Elsewhere, None, false)), ["settings", "report"]);
    // With the service there and no machine, New Machine is offered, and no All Machines or bar.
    assert_eq!(keys(&offered(Here::Elsewhere, Some(&[]), false)), ["new", "settings", "report"]);
}

#[test]
fn the_bars_entry_says_what_it_does_now() {
    let machines = machines();
    let named = |machine_bar| {
        let now = Now {
            here: Here::Elsewhere,
            machines: Some(&machines),
            addressed: &everyone,
            can_look: false,
            machine_bar,
        };
        entries(&now).into_iter().find(|entry| entry.key == "bar").unwrap()
    };
    assert_eq!(named(true).name, "Hide Machine Bar");
    assert_eq!(named(false).name, "Show Machine Bar");
    assert_eq!(named(false).steps, [Step::MachineBar]);
}

#[test]
fn a_query_finds_entries_by_the_starts_of_their_words_in_three_runs() {
    let machines = machines();
    let list = offered(Here::Machine("gaming".into(), Section::Overview), Some(&machines), true);
    let found =
        |query: &str| keys(&matching(&list, query)).into_iter().map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(found(""), keys(&list), "an empty query finds every entry, in order");
    assert_eq!(found("   "), keys(&list));
    // Names that begin with it, in the palette's order.
    assert_eq!(found("st"), ["section Storage:gaming", "start:media", "stop:gaming", "stop:build-box"]);
    // By the names the window has for them.
    assert_eq!(found("shut"), ["stop:gaming", "stop:build-box"]);
    assert_eq!(found("sharing"), ["section Sharing:gaming"]);
    // And by the ones people know them by, after those.
    assert_eq!(found("stop"), ["stop:gaming", "stop:build-box"]);
    assert_eq!(found("stop box"), ["stop:build-box"]);
    assert_eq!(found("remote view"), ["section Sharing:gaming"]);
    // Then those of a machine whose name begins with it, then the rest.
    assert_eq!(found("media"), ["go:media", "start:media"]);
    assert_eq!(found("box sh"), ["stop:build-box"]);
    assert_eq!(found("o"), ["screen:gaming", "go:office"]);
    assert_eq!(
        found("gam"),
        [
            "screen:gaming",
            "stop:gaming",
            "section Sharing:gaming",
            "section Hardware:gaming",
            "section Network:gaming",
            "section Storage:gaming"
        ]
    );
    // Any case, any order of the words.
    assert_eq!(found("MEDIA start"), ["start:media"]);
    assert_eq!(found("start med"), ["start:media"]);
    // A name's parts are words: build-box is found by box, and by build-b.
    assert_eq!(found("box"), ["go:build-box", "stop:build-box"]);
    assert_eq!(found("build-b"), ["go:build-box", "stop:build-box"]);
    assert_eq!(found("go"), ["go:media", "go:build-box", "go:office"]);
    assert_eq!(found("report"), ["report"]);
    assert_eq!(found("updates"), ["look"]);
    assert_eq!(found("new"), ["new"]);
    assert_eq!(found("all"), ["all"]);
    assert_eq!(found("bar"), ["bar"]);
    // The middle of a word isn't its start.
    assert!(found("aming").is_empty());
    assert!(found("delete").is_empty());
}

#[test]
fn the_keys_move_and_run_and_ctrl_k_is_only_ctrl_k() {
    assert_eq!(Key::of(0x26), Some(Key::Up));
    assert_eq!(Key::of(0x28), Some(Key::Down));
    assert_eq!(Key::of(0x0D), Some(Key::Run));
    assert_eq!(Key::of(0x1B), None, "Escape is the dialog's");
    assert_eq!(Key::of(0x41), None, "letters are typed");
    assert_eq!(moved(0, Key::Up, 5), 0);
    assert_eq!(moved(0, Key::Down, 5), 1);
    assert_eq!(moved(4, Key::Down, 5), 4);
    assert_eq!(moved(0, Key::Down, 0), 0);
    assert!(is_palette_key(0x4B, true, false, false));
    assert!(!is_palette_key(0x4B, false, false, false), "K alone is typed");
    assert!(!is_palette_key(0x4B, true, true, false), "AltGr is Ctrl+Alt");
    assert!(!is_palette_key(0x4B, true, false, true));
    assert!(!is_palette_key(0x4C, true, false, false));
}

#[test]
fn the_buttons_and_the_palette_agree_on_what_can_be_done() {
    for state in [
        State::Off,
        State::Installing,
        State::Starting,
        State::Running,
        State::Paused,
        State::Stopping,
        State::StoppingStalled,
        State::Failed,
    ] {
        let on = matches!(state, State::Running | State::Paused);
        let windows = machine("m", System::Windows, state);
        assert_eq!(can_start(&windows), matches!(state, State::Off | State::Failed), "{state:?}");
        assert_eq!(can_ask_to_stop(&windows), on || state == State::Starting, "{state:?}");
        assert!(!can_pause(&windows), "it's on Hyper-V");
        assert_eq!(can_continue(&windows), state == State::Paused, "{state:?}");
        let stopping = matches!(state, State::Stopping | State::StoppingStalled);
        assert_eq!(can_force_stop(&windows), stopping, "{state:?}");
        // A program in it may ask whether to save something, so its screen is there while it stops too.
        let screen = on || stopping;
        assert_eq!(can_open_screen(&windows, true), screen, "{state:?}");
        assert!(!can_open_screen(&windows, false));
        // A Linux guest's screen is Guesthouse's viewer's alone, which needs no address.
        let linux = machine("l", System::Linux, state);
        assert_eq!(can_open_screen(&linux, false), screen, "{state:?}");
        let server = Machine { desktop: None, ..machine("s", System::Linux, state) };
        assert!(!can_open_screen(&server, true), "a server has no screen to open");
        // Seen: the owner's Arch, started from its drive, had no Open screen, as its record names no
        // desktop. It's the user's own system, so its screen is offered.
        let drive = guesthouse_control::DriveSource::numbered(1, &[1, 2]);
        let own = Machine { desktop: None, drive: Some(drive), ..machine("a", System::Linux, state) };
        assert_eq!(can_open_screen(&own, false), screen, "{state:?}");
        // The palette says how it's shut down, and leaves asking its guest to the ones that can be.
        for (machine, how) in [(own, "from inside it"), (linux, "asks its guest")] {
            let list = offered(Here::Elsewhere, Some(&[machine]), false);
            let stop = list.iter().find(|entry| entry.key.starts_with("stop:"));
            let said = (on || state == State::Starting).then_some(how);
            assert_eq!(stop.map(|entry| entry.hint.as_str()), said, "{state:?}");
        }
    }
}

#[test]
fn pause_and_continue_are_offered_only_where_the_service_takes_them() {
    let own = Machine {
        vmm_backend: VmmBackend::Native,
        chosen_card: Card::None,
        ..machine("own", System::Linux, State::Running)
    };
    let paused = Machine { state: State::Paused, ..own.clone() };
    let of_it = |machine: &Machine, here| {
        let list = offered(here, Some(std::slice::from_ref(machine)), false);
        let is_it = |entry: &&Entry| entry.key.starts_with("pause:") || entry.key.starts_with("continue:");
        list.iter().filter(is_it).map(|entry| (entry.name.clone(), entry.steps.clone())).collect::<Vec<_>>()
    };
    let page = || Here::Machine("own".into(), Section::Overview);
    let open = || Step::Open("own".into());
    assert_eq!(of_it(&own, page()), [("Pause".into(), vec![Step::Pause])]);
    assert_eq!(of_it(&own, Here::Elsewhere), [("Pause own".into(), vec![open(), Step::Pause])]);
    assert_eq!(of_it(&paused, page()), [("Continue".into(), vec![Step::Continue])]);
    assert_eq!(of_it(&paused, Here::Elsewhere), [("Continue own".into(), vec![open(), Step::Continue])]);
    for not in [
        Machine { vmm_backend: VmmBackend::HyperV, ..own.clone() },
        Machine { chosen_card: Card::Default, ..own.clone() },
        Machine { set_up: false, ..own.clone() },
        Machine { needs_owner: true, ..own.clone() },
        Machine { state: State::Stopping, ..own.clone() },
        Machine { needs_owner: true, ..paused.clone() },
    ] {
        assert_eq!(of_it(&not, page()), [], "{not:?}");
    }
    let list = offered(page(), Some(&[paused]), false);
    assert_eq!(keys(&matching(&list, "resume")), ["continue:own"]);
}

#[test]
fn a_machine_that_needs_an_owner_is_only_gone_to() {
    let machines: Vec<Machine> =
        machines().into_iter().map(|machine| Machine { needs_owner: true, ..machine }).collect();
    let list = offered(Here::Machine("gaming".into(), Section::Overview), Some(&machines), false);
    assert_eq!(
        keys(&list),
        ["go:media", "go:build-box", "go:office", "all", "new", "settings", "bar", "report"]
    );
}
