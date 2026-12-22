//! What Overview's cards beside the screen say a machine is made of, and what they leave out.

use super::{app_with, machines};
use crate::actions::storage::Read;
use crate::app::refresh::{self, Asked};
use crate::app::{App, Message};
use guesthouse_app_core::machine_use::Use;
use guesthouse_app_core::network::Mode;
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::testing::Scratch;
use guesthouse_ui::MachineVm;
use guesthouse_ui::model::SpecsVm;

const GIB: u64 = 1 << 30;

fn windows(app: &App) -> MachineVm {
    crate::view_model::build(app).machines[0].clone()
}

#[test]
fn the_specs_are_the_machine_s_settings_in_short() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let machine = &mut app.entry_mut("w11").unwrap().machine;
    (machine.cores, machine.ram_gib, machine.automatic_ram) = (8, 16, false);
    let said = SpecsVm {
        graphics: "GPU-PV".into(),
        processor: "8 cores".into(),
        memory: "16 GB".into(),
        // Not read yet: left out, and never guessed.
        disk: String::new(),
        network: "Shared".into(),
    };
    assert_eq!(windows(&app).specs, said);

    let machine = &mut app.entry_mut("w11").unwrap().machine;
    (machine.cores, machine.automatic_ram, machine.network_mode) = (1, true, Mode::None);
    let specs = windows(&app).specs;
    assert_eq!((specs.processor.as_str(), specs.memory.as_str()), ("1 core", "Automatic"));
    assert_eq!(specs.network, "Off");
    // It follows this PC, so the count saved is not what it has.
    app.entry_mut("w11").unwrap().machine.cpu_placement.entire_cpu = true;
    assert_eq!(windows(&app).specs.processor, "Entire CPU");
}

#[test]
fn the_disk_s_size_is_said_once_it_is_read() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let read = |disk| Read { disk, ..Read::default() };
    app.areas.storage.reads.insert("w11".into(), read(Some(Ok(64.0))));
    let model = crate::view_model::build(&app);
    assert_eq!(model.machines[0].specs.disk, "64 GB");
    assert_eq!(model.machines[1].specs.disk, "", "the other machine's isn't");
    // Storage says what is wrong with a disk that can't be read; here there is only no size.
    app.areas.storage.reads.insert("w11".into(), read(Some(Err("Could not read the disk".into()))));
    assert_eq!(windows(&app).specs.disk, "");
}

/// The memory card's shares in GB: all there is, the system's, the other machines' and the machine's.
fn card(app: &App, id: &str) -> Option<[f64; 4]> {
    let model = crate::view_model::build(app);
    let memory = model.machines.iter().find(|machine| machine.id == id)?.memory?;
    let gigabytes = |mib: u64| (mib as f64 / 102.4).round() / 10.0;
    Some([memory.total, memory.host, memory.others, memory.machine].map(gigabytes))
}

fn runs(app: &mut App, id: &str, memory_bytes: Option<u64>) {
    let entry = app.entry_mut(id).unwrap();
    entry.status.state = State::Running;
    entry.taking = Some(Use { memory_bytes, ..Use::default() });
}

#[test]
fn the_memory_card_says_who_holds_this_pc_s_memory() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.entry_mut("ubuntu").unwrap().machine.ram_gib = 8;
    assert_eq!(card(&app, "ubuntu"), None, "nothing is read yet");

    // 20 GB of 64 are used. One that is off is weighed by what it is set to have.
    app.ram = Some((64 * GIB, 44 * GIB));
    assert_eq!(card(&app, "ubuntu"), Some([64.0, 20.0, 0.0, 8.0]));
    runs(&mut app, "w11", Some(12 * GIB));
    assert_eq!(card(&app, "ubuntu"), Some([64.0, 8.0, 12.0, 8.0]));
    assert_eq!(card(&app, "w11"), Some([64.0, 8.0, 0.0, 12.0]));
    runs(&mut app, "ubuntu", Some(3 * GIB));
    assert_eq!(card(&app, "w11"), Some([64.0, 5.0, 3.0, 12.0]));

    // More than the kernel calls used is the system's loss, never more than there is.
    runs(&mut app, "ubuntu", Some(30 * GIB));
    assert_eq!(card(&app, "w11"), Some([64.0, 0.0, 30.0, 12.0]));
    runs(&mut app, "ubuntu", Some(90 * GIB));
    assert_eq!(card(&app, "w11"), Some([64.0, 0.0, 52.0, 12.0]));
}

#[test]
fn the_memory_card_is_left_out_where_a_figure_is_missing() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.ram = Some((64 * GIB, 44 * GIB));
    // What Automatic will get is known only as it starts, and what it holds once it runs.
    app.entry_mut("w11").unwrap().machine.automatic_ram = true;
    assert_eq!(card(&app, "w11"), None);
    runs(&mut app, "w11", Some(12 * GIB));
    assert!(card(&app, "w11").is_some());
    // One that runs and couldn't be read has no card, and is the system's on another's.
    app.entry_mut("ubuntu").unwrap().machine.ram_gib = 8;
    runs(&mut app, "w11", None);
    assert_eq!(card(&app, "w11"), None);
    assert_eq!(card(&app, "ubuntu"), Some([64.0, 20.0, 0.0, 8.0]));
}

/// The figures move all the time, and each change of the model draws the window again.
#[test]
fn a_change_too_small_to_say_leaves_the_window_as_it_is() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    app.entry_mut("ubuntu").unwrap().machine.ram_gib = 8;
    app.ram = Some((64 * GIB, 44 * GIB));
    let before = crate::view_model::build(&app);
    app.ram = Some((64 * GIB, 44 * GIB - (20 << 20)));
    assert!(crate::view_model::build(&app) == before);
    app.ram = Some((64 * GIB, 44 * GIB - (200 << 20)));
    assert_eq!(card(&app, "ubuntu"), Some([64.0, 20.2, 0.0, 8.0]));
}

/// The look each second reads this PC's memory, and what a paused machine still holds of it.
#[test]
fn a_look_brings_the_memory_card_its_figures() {
    let scratch = Scratch::new();
    let mut app = app_with(&scratch, machines(&scratch));
    let context = app.context.clone();
    let machine = app.entry("w11").unwrap().machine.clone();
    let meminfo = |available: u64| {
        let text = format!("MemTotal: {} kB\nMemAvailable: {} kB\n", 64 << 20, available << 20);
        std::fs::write(&context.meminfo, text).unwrap();
    };
    let look = |app: &mut App| {
        let asked = Asked {
            machines: app.machines.iter().map(|entry| entry.machine.clone()).collect(),
            running_before: Default::default(),
            checked: false,
            pictures_before: Default::default(),
            writes_at_look: app.writes,
            tidy: false,
        };
        app.update(Message::Looked(Box::new(refresh::look(&context, asked))));
    };
    context.make_run_folder(None).unwrap();
    guesthouse_app_core::pause::write_note(&context, &machine).unwrap();
    let process = context.processes.join("40");
    std::fs::create_dir_all(&process).unwrap();
    let words = [
        context.paths.qemu.display().to_string(),
        format!("unix:{}/qmp.sock,server=on", context.run_folder(None).display()),
        format!("file={},format=qcow2", machine.disk),
    ];
    std::fs::write(process.join("cmdline"), words.join("\0") + "\0").unwrap();
    std::fs::write(process.join("stat"), "40 (qemu) S 1 40 40 0 -1 0 0 0 0 0 7 5 0 0 20 0 1 0 900 1 2")
        .unwrap();
    std::fs::write(process.join("status"), format!("VmRSS:\t{} kB\n", 12 << 20)).unwrap();

    meminfo(44);
    look(&mut app);
    assert_eq!(app.entry("w11").unwrap().status.state, State::Paused);
    assert_eq!(card(&app, "w11"), Some([64.0, 8.0, 0.0, 12.0]));
    assert!(windows(&app).use_rows.is_empty(), "a paused machine's use is not told");
    meminfo(30);
    look(&mut app);
    assert_eq!(card(&app, "w11"), Some([64.0, 22.0, 0.0, 12.0]));
    std::fs::remove_file(&context.meminfo).unwrap();
    look(&mut app);
    assert_eq!(card(&app, "w11"), None, "and none once the kernel doesn't say");
}
