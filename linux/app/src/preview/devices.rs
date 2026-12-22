//! The Devices area's preview stages: each a name for `GUESTHOUSE_APP_PREVIEW` and what it does to
//! the app with the made-up machines (`preview/mod.rs`). The preview runs no job, so what the area
//! reads from files is made up here as well.

use super::{Stage, on};
use crate::actions::devices::Asked;
use crate::actions::devices::apps::{AppsShown, solid_png};
use crate::actions::devices::facts::{DevicesFacts, RecipeFacts};
use crate::actions::devices::plugins::{PluginFact, PluginFacts};
use crate::actions::devices::usb::UsbFacts;
use crate::app::App;
use guesthouse_app_core::app_windows::page::{Found, Row};
use guesthouse_app_core::plugins::{OnMachine, PluginRun, RunState, Said};
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::usb::UsbDevice;
use guesthouse_plugins_core::link::Level;
use guesthouse_plugins_core::{AskAgain, Entry, Manifest, Source};
use guesthouse_ui::areas::placement::CardId;

pub const STAGES: &[Stage] = &[
    ("devices-overview", |app| {
        app.tab = on(CardId::Guest);
        made_up(app, "w11");
        // The GPU card too, to see where the areas' cards sit against each other.
        super::display::made_up(app, "w11");
        app.areas.devices.explained = Some("recipe".into());
    }),
    ("devices-running", |app| {
        app.tab = on(CardId::Processor);
        made_up(app, "w11");
        if let Some(entry) = app.entry_mut("w11") {
            entry.status.state = State::Running;
            entry.status.slot = Some(1);
        }
    }),
    ("devices-remove", |app| {
        app.tab = on(CardId::Machine);
        made_up(app, "w11");
        app.areas.devices.question = Some(("w11".into(), Asked::Remove { owned: true }));
    }),
    ("devices-advanced", |app| {
        app.tab = on(CardId::Processor);
        made_up(app, "w11");
        if let Some(facts) = app.areas.devices.facts.as_mut() {
            facts.vcache = "On the V-Cache cores, CPUs 0-7,16-23".into();
        }
    }),
    ("devices-full-cpu", |app| {
        app.tab = on(CardId::Processor);
        made_up(app, "w11");
        if let Some(entry) = app.entry_mut("w11") {
            entry.machine.cpu_placement.entire_cpu = true;
            entry.machine.cpu_placement.automatic = true;
        }
        if let Some(facts) = app.areas.devices.facts.as_mut() {
            facts.host_cores = 16;
            facts.cpu_placement.cores = 16;
            facts.cpu_placement.threads = 32;
            facts.cpu_placement.cache = 16;
        }
    }),
    ("devices-usb", |app| {
        app.tab = on(CardId::Usb);
        if let Some(entry) = app.entry_mut("w11") {
            entry.status.state = State::Running;
            entry.status.slot = Some(1);
        }
        let device = |name: &str, address: u32, roles: &[&str]| UsbDevice {
            bus: 1,
            address,
            vendor: "046d".into(),
            product: format!("c5{address:02}"),
            name: name.into(),
            functions: Vec::new(),
            instance: None,
            interface_classes: Vec::new(),
            roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        };
        let devices = vec![
            device("Logitech USB Receiver", 3, &["keyboard", "mouse"]),
            device("Xbox Wireless Controller", 4, &[]),
            device("SanDisk Ultra", 5, &["disk"]),
        ];
        let question = Asked::AttachInUse(devices[2].clone());
        app.areas.devices.usb.facts = Some(UsbFacts {
            models: None,
            machine: "w11".into(),
            running: true,
            providers: Default::default(),
            checked: true,
            attached: [devices[1].qemu_id()].into(),
            labels: Default::default(),
            devices,
        });
        app.areas.devices.question = Some(("w11".into(), question));
    }),
    ("devices-apps", |app| {
        app.tab = on(CardId::Apps);
        if let Some(entry) = app.entry_mut("w11") {
            entry.status.state = State::Running;
            entry.status.slot = Some(1);
        }
        let row = |name: &str, open: usize, in_launcher: bool, minor: bool| Row {
            name: name.into(),
            program: format!("{name}.exe"),
            start_menu: true,
            target: format!("C:\\Program Files\\{name}\\{name}.exe"),
            app_id: format!("guesthouse-w11-{}", name.to_lowercase().replace(' ', "-")),
            icon: None,
            open: Some(open),
            in_launcher,
            minor,
        };
        let rows = vec![
            row("File Explorer", 1, true, false),
            row("Notepad", 0, false, false),
            row("Steam", 2, true, false),
            row("Visual Studio Code", 0, false, false),
            row("Character Map", 0, false, true),
            row("Steam Uninstall", 0, false, true),
        ];
        app.areas.devices.apps.opening.insert(rows[3].app_id.clone());
        // Three of them with icons, as the guest sends them, and the others with none.
        let colours = [[0xf9, 0xc2, 0x2e, 0xff], [0x2b, 0x8a, 0xe2, 0xff], [0x1b, 0x28, 0x38, 0xff]];
        let images = rows
            .iter()
            .take(3)
            .zip(colours)
            .map(|(row, colour)| (row.app_id.clone(), guesthouse_ui::png_image(solid_png(32, colour))))
            .collect();
        app.areas.devices.apps.shown = Some(AppsShown {
            machine: "w11".into(),
            on: true,
            forward: Some(true),
            state: State::Running,
            entries: 2,
            rows,
            images,
            found: Some(Found { apps: Vec::new(), windows: Vec::new() }),
        });
    }),
    ("devices-apps-restart", |app| {
        app.tab = on(CardId::Apps);
        if let Some(entry) = app.entry_mut("w11") {
            entry.status.state = State::Running;
            entry.status.slot = Some(1);
        }
        let entry = |name: &str| Row {
            name: name.into(),
            program: format!("{name}.exe"),
            start_menu: true,
            target: format!("{name}.exe"),
            app_id: format!("guesthouse-w11-{}", name.to_lowercase()),
            icon: None,
            open: None,
            in_launcher: true,
            minor: false,
        };
        app.areas.devices.apps.shown = Some(AppsShown {
            machine: "w11".into(),
            on: true,
            forward: Some(false),
            state: State::Running,
            entries: 2,
            rows: vec![entry("Notepad"), entry("Steam")],
            ..AppsShown::default()
        });
    }),
    ("devices-apps-off", |app| {
        app.tab = on(CardId::Apps);
        app.areas.devices.apps.shown =
            Some(AppsShown { machine: "w11".into(), on: false, state: State::Off, ..AppsShown::default() });
    }),
    ("devices-plugin-zip", |app| {
        app.tab = on(CardId::Plugins);
        made_up(app, "w11");
        made_up_plugins(app);
        let question = Asked::InstallZip {
            trust: false,
            license: Some(include_str!("../../../../LICENSE").into()),
            name: "Pad bridge 1.2.0".into(),
            sentences: guesthouse_plugins_core::sentences(&pad_bridge()),
            permissions: crate::actions::devices::plugins::permissions(&pad_bridge()),
            sha256: "0".repeat(64),
        };
        app.areas.devices.question = Some(("w11".into(), question));
    }),
    ("devices-plugins", |app| {
        app.tab = on(CardId::Plugins);
        made_up(app, "w11");
        made_up_plugins(app);
        let question = Asked::PluginConsent {
            trust: false,
            id: "pad-bridge".into(),
            name: "Pad bridge".into(),
            sentences: guesthouse_plugins_core::sentences(&pad_bridge()),
            permissions: crate::actions::devices::plugins::permissions(&pad_bridge()),
            sha256: "0".repeat(64),
        };
        app.areas.devices.question = Some(("w11".into(), question));
    }),
];

fn pad_bridge() -> Manifest {
    let text = "api = 1\nid = \"pad-bridge\"\nname = \"Pad bridge\"\nversion = \"1.2.0\"\n\
                description = \"Game pads in Windows, as this PC sees them.\"\nrun = \"bin/pad-bridge\"\n\
                capabilities = [\"events\", \"usb-devices\"]\n[[usb_devices]]\nmatch = \"045e:*\"\n";
    Manifest::parse(text).expect("the made-up manifest")
}

/// What the Plugins card's job would have read: one plugin running, with a setting of each kind, one
/// that waits to be agreed to, one on that changed since, and one on that needs a newer Guesthouse.
fn made_up_plugins(app: &mut App) {
    let watcher = Manifest::parse(
        "api = 1\nid = \"watcher\"\nname = \"Watcher\"\nversion = \"2.0.0\"\nrun = \"external\"\n\
         capabilities = [\"events\"]\n\
         [[setting]]\nkey = \"sound\"\nlabel = \"Sound on Changes\"\nkind = \"toggle\"\ndefault = true\n\
         [[setting]]\nkey = \"look\"\nlabel = \"Look\"\nkind = \"choice\"\nchoices = [\"Plain\", \"Bold\"]\n\
         default = \"Plain\"\nscope = \"app\"\n\
         [[setting]]\nkey = \"every\"\nlabel = \"Seconds Between Looks\"\nkind = \"number\"\nmin = 1\ndefault = 5\n\
         [[setting]]\nkey = \"greeting\"\nlabel = \"Greeting\"\nkind = \"text\"\ndefault = \"Hello\"\n",
    )
    .expect("the made-up manifest");
    let plain = Manifest { settings: Vec::new(), ..watcher.clone() };
    let values = |manifest: &Manifest| {
        manifest.settings.iter().map(|setting| (setting.key.clone(), setting.default.clone())).collect()
    };
    let entry = |manifest: Manifest| Entry {
        source: Source::Yours,
        folder: format!("/example/plugins/{}", manifest.id).into(),
        manifest,
    };
    let mut running = PluginRun::new(RunState::Waiting);
    running.connected = true;
    running.said = Some(Said { level: Level::Ok, text: "Watching the screen".into() });
    let plugins = vec![
        PluginFact {
            remembered: false,
            license: Some(include_str!("../../../../LICENSE").into()),
            on: OnMachine {
                entry: entry(pad_bridge()),
                enabled: false,
                waits: Some(AskAgain::NotAdded),
                unfit: None,
                folder_sha256: Some("0".repeat(64)),
                settings: values(&pad_bridge()),
            },
            run: None,
        },
        PluginFact {
            remembered: false,
            license: None,
            on: OnMachine {
                entry: entry(watcher.clone()),
                enabled: true,
                waits: None,
                unfit: None,
                folder_sha256: Some("1".repeat(64)),
                settings: values(&watcher),
            },
            run: Some(running),
        },
        // On, and changed since the yes: Turn On asks again, and Turn Off stays.
        PluginFact {
            remembered: false,
            license: None,
            on: OnMachine {
                entry: entry(Manifest { id: "changed".into(), name: "Changed".into(), ..plain.clone() }),
                enabled: true,
                waits: Some(AskAgain::Changed),
                unfit: None,
                folder_sha256: Some("2".repeat(64)),
                settings: Default::default(),
            },
            run: None,
        },
        // On, and made for a newer Guesthouse: only Turn Off.
        PluginFact {
            remembered: false,
            license: None,
            on: OnMachine {
                entry: entry(Manifest { id: "newer".into(), name: "Newer".into(), ..plain }),
                enabled: true,
                waits: None,
                unfit: Some("Newer needs Guesthouse 9.0 or newer, and this is 0.20.1.".into()),
                folder_sha256: Some("3".repeat(64)),
                settings: Default::default(),
            },
            run: None,
        },
    ];
    app.areas.devices.plugins.facts =
        Some(PluginFacts { machine: "w11".into(), plugins, problems: Vec::new() });
}

/// What the facts job would have read for a machine made from a recipe, lean, with folders left out
/// of Defender's scanning.
fn made_up(app: &mut App, id: &str) {
    let mut facts = DevicesFacts::unknown(id);
    facts.ram_said = "Up to 73 GiB. This PC has 96 GiB, and keeps some for itself and the GPU.".into();
    facts.recipe = Some(RecipeFacts {
        name: "Steam".into(),
        said: "From Guesthouse's shelf. Its steps ran at the first start, and all of them worked.".into(),
        runs: "winget install Valve.Steam\nReboot".into(),
    });
    facts.lean = Some(None);
    facts.scanning = Some("Defender leaves C:\\Games out of its scanning.".into());
    facts.folders = format!("/var/lib/guesthouse-vms/{id}");
    app.areas.devices.facts = Some(facts);
}
