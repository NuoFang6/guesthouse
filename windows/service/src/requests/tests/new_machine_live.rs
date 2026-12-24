//! A new Linux machine of the app's on Guesthouse's own VMM, through the service's own code: from the firmware as
//! it's installed, over the start that sets the guest up, to the start of what was set up. Only the switch that
//! keeps the app's machines from it is passed by, as the parts are the test's. It draws nothing, and nothing leaves
//! this PC.
//!
//! `GUESTHOUSE_TEST_FIRMWARE` names the folder that `windows/firmware/build.ps1` wrote. Without it the test is
//! skipped.

#[path = "../../../../../shared/vmm/src/machine/windows_x86_64/tests/firmware/efi.rs"]
#[allow(dead_code)] // the VMM's tests have the rest
pub mod efi;

use super::native_vmm_live::build::{DATA_AT, calls, initrd, program};
use super::native_vmm_live::needs::{for_every_container, skipped, vmm_and_kernel};
use super::native_vmm_live::{Viewer, free_ports, has_a_preview, own_name};
use super::network::{log, problems, start_and_run};
use super::*;
use efi::{EfiProgram, PROGRAM, fat, load_option};
use guesthouse_firmware_store::{
    BOOT_SERVICE, GLOBAL, NON_VOLATILE, RUNTIME, Store as Variables, Time, Variable,
};
use guesthouse_host_windows::firmware_state::{Held, held, of_hyper_v, variables};
use guesthouse_host_windows::record::files_disk;
use guesthouse_host_windows::snapshots;
use guesthouse_host_windows::windows::RealDisks;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Running};
use guesthouse_vmm::machine::DiskSpec;
use guesthouse_vmm::storage::{BlockBackend, open_machine_disk};
use std::time::Instant;

/// How long a start may take, which is far more than it does even on a busy PC.
pub const LIMIT: Duration = Duration::from_secs(180);
/// What the installer adds to what the firmware starts, as real ones do.
const ENTRY: &str = "Boot0A00";
pub const FINISHED: &str = "guesthouse-install-finished";
const KEPT: u32 = NON_VOLATILE | BOOT_SERVICE | RUNTIME;
pub const GREETING: &str = "guesthouse: started from its own disk";
/// What the guest writes behind the files on its disk, and where.
pub const WRITTEN: &str = "guesthouse: this is the guest's";
pub const PLACE: usize = 60 << 20;
pub const DISK: usize = 64 << 20;

/// Stands in for a distribution's installer: it adds an entry for the machine's own disk, says that it's done and
/// turns the machine off. What it would have put on that disk is there already.
pub fn installer() -> Vec<u8> {
    // The first disk, in the second place on the PC's first bus.
    let bus = [2, 1, 12, 0, 0xd0, 0x41, 0x03, 0x0a, 0, 0, 0, 0];
    let disk = [&bus[..], &[1, 1, 6, 0, 0, 2]].concat();
    let entry = load_option("Linux", &disk, r"initrd=\INITRD console=ttyS0 panic=-1 quiet");
    let mut program = EfiProgram::new();
    let (at, order, off) = (program.put(&entry), program.put(&[0, 0x0a]), program.put(&[1]));
    program.variable(EfiProgram::SET, ENTRY, GLOBAL, KEPT, entry.len() as u32, at);
    program.variable(EfiProgram::SET, "BootOrder", GLOBAL, KEPT, 2, order);
    program.say(&format!("\r\n{FINISHED}\r\n"));
    program.reset_until(off, 1);
    program.file()
}

/// The guest that was set up.
fn system(kernel: &[u8]) -> Vec<u8> {
    fat(&[(PROGRAM, kernel), ("INITRD", &first_files())])
}

/// What Linux starts there: a program that writes to its first disk, says so and turns the machine off.
pub fn first_files() -> Vec<u8> {
    let [write, open, pwrite, sync, mount, reboot] = [1, 2, 18, 74, 165, 169];
    const POWER_OFF: u64 = 0x4321_fedc;
    // 0 to 2 are the console.
    const DISK: u64 = 3;
    let mut data = Vec::new();
    let mut text = |text: &str| {
        let at = DATA_AT + data.len() as u64;
        data.extend(text.as_bytes());
        data.push(0);
        at
    };
    let (devices, folder, disk) = (text("devtmpfs"), text("/dev"), text("/dev/vda"));
    let line = format!("{GREETING}\n");
    let (greeting, written) = (text(&line), text(WRITTEN));
    let code = calls(&[
        (mount, &[devices, folder, devices, 0, 0]),
        (open, &[disk, 2]),
        (pwrite, &[DISK, written, WRITTEN.len() as u64, PLACE as u64]),
        (sync, &[DISK]),
        (write, &[1, greeting, line.len() as u64]),
        (reboot, &[0xfee1_dead, 672_274_793, POWER_OFF]),
    ]);
    initrd(program(&code, &data))
}

/// The disk as the VMM has it, which also takes one that is on a snapshot.
fn opened(disk: &Path) -> Arc<dyn BlockBackend> {
    let of_a_machine = guesthouse_vmm::MachineConfig {
        disk_cow: guesthouse_vmm::DiskCowMode::Off,
        ..guesthouse_vmm::MachineConfig::default()
    };
    open_machine_disk(&of_a_machine, &DiskSpec::from_path(disk.into()), "test".into()).unwrap()
}

pub fn make_disk(disk: &Path, contents: &[u8]) {
    let _ = fs::remove_file(disk);
    guesthouse_hcs::disk::create_vhdx(disk, DISK as u64).unwrap();
    let opened = opened(disk);
    // SAFETY: it's as long as it says, and nothing changes it while it's read.
    unsafe { opened.writev(0, &[(contents.as_ptr(), contents.len())]) }.unwrap();
    opened.flush().unwrap();
}

pub fn read_disk(disk: &Path) -> Vec<u8> {
    let mut contents = vec![0; DISK];
    // SAFETY: it's as long as it says, and nothing else has it.
    unsafe { opened(disk).readv(0, &mut [(contents.as_mut_ptr(), contents.len())]) }.unwrap();
    contents
}

/// Puts the firmware where the installer does, as every container may read it there.
pub fn install_firmware(built: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for name in ["OVMF_CODE.fd", "OVMF_VARS.fd", "OVMF_VARS.secboot.fd"] {
        fs::copy(built.join(name), to.join(name)).unwrap();
        for_every_container(&to.join(name));
    }
}

/// Ends the machine when the test fails too.
struct Ends(Arc<Running>, String);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.end(&self.1);
    }
}

/// A Linux machine of the app's that was just made, with disks that are only pretended.
struct New {
    name: String,
    /// Before the setup, whose folder the VMM has files in.
    _ends: Ends,
    running: Arc<Running>,
    setup: Setup,
    kernel: Vec<u8>,
    /// The variables that each machine starts from.
    template: PathBuf,
}

/// `None` if this PC hasn't what it takes, which is said.
fn new_on_the_own_vmm(test: &str) -> Option<New> {
    let (vmm, kernel) = vmm_and_kernel()?;
    let name = own_name(test);
    let Some(firmware) = std::env::var_os("GUESTHOUSE_TEST_FIRMWARE").map(PathBuf::from) else {
        skipped("GUESTHOUSE_TEST_FIRMWARE doesn't name a built firmware");
        return None;
    };
    let files = std::env::temp_dir().join(format!("gh-requests-{test}-{}", std::process::id()));
    let installed = files.join("installed");
    let parts = Parts {
        vmm,
        sound_helper: None,
        camera_helper: None,
        tpm: files.join("none"),
        ..Parts::in_folder(&installed)
    };
    let running = Arc::new(Running::with(parts));
    let ends = Ends(Arc::clone(&running), vm_id(&name));
    let boots: Box<Boots> = {
        let running = Arc::clone(&running);
        Box::new(move |settings, sink, stop, ctl| {
            let settings = BootSettings { jail: false, ..settings.clone() };
            native_vmm::boot(&settings, &HeldShares::default(), sink, stop, ctl, &running)
        })
    };
    let work = Pretend {
        native_vmm: NativeVmm { available: true, reason: None },
        linux_installer: Some(files.join("image.iso")),
        boots: Some(boots),
        ..Pretend::default()
    };
    let setup = setup(test, work);
    assert_eq!(setup.root, files);
    install_firmware(&firmware, &installed.join("firmware"));
    let template = installed.join("firmware").join("OVMF_VARS.fd");
    fs::write(files.join("image.iso"), [0; 4096]).unwrap();

    let service = &setup.service;
    let machine = NewMachine { card: Card::None, ..new_machine(&setup, &name) };
    assert_eq!(ask(service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    let settings = MachineSettings { vmm_backend: VmmBackend::Native, ..hardware(2048, Card::None) };
    assert_eq!(ask(service, Request::Change { name: name.clone(), settings }), [Answer::Ok]);
    let [ssh, _] = free_ports();
    service.machines().lock().get_mut(&name).unwrap().settings.ssh_port = Some(ssh);
    Some(New { name, _ends: ends, running, setup, kernel: fs::read(kernel).unwrap(), template })
}

#[test]
fn a_new_machine_is_set_up_and_started_from_its_own_disk_on_the_own_vmm() {
    let Some(new) = new_on_the_own_vmm("setup") else { return };
    let (service, name) = (&new.setup.service, &*new.name);
    let template = fs::read(&new.template).unwrap();

    // Its two disks, in place of those that making it only pretended.
    let store = &service.machines().store;
    let (disk, copy) = (store.disk(name), store.installer(name));
    let mut own = system(&new.kernel);
    make_disk(&disk, &own);
    own.resize(DISK, 0);
    make_disk(&files_disk(&disk), &fat(&[(PROGRAM, &installer())]));
    let installs = fs::read(files_disk(&disk)).unwrap();
    let record = || Record::load(&disk).unwrap();
    assert_eq!((record().installed, record().installer, copy.is_file()), (false, Some(copy.clone()), true));
    assert_eq!(held(&disk, &record()), Ok(Held::Nobody));

    let start = || {
        let before = log(service, name).len();
        assert_eq!(ask(service, Request::Start { name: name.into() }), [Answer::Ok]);
        let started = Instant::now();
        loop {
            let over = {
                let machines = service.machines().lock();
                machines[name].state == State::Off && machines[name].idle()
            };
            if over {
                return log(service, name).split_off(before);
            }
            assert!(started.elapsed() < LIMIT, "{:?}", log(service, name));
            thread::sleep(Duration::from_millis(20));
        }
    };
    let guest_said = |log: &[Event], line: &str| {
        log.iter().filter(|event| matches!(event, Event::Guest(said) if said.contains(line))).count()
    };
    let told = |log: &[Event], line: &str| {
        log.iter().filter(|event| matches!(event, Event::Note(said) if said.contains(line))).count()
    };

    // Set up, by what is on the files disk.
    let first = start();
    assert_eq!(problems(service, name), [""; 0], "{first:?}");
    assert_eq!((guest_said(&first, FINISHED), guest_said(&first, GREETING)), (1, 0), "{first:?}");
    assert_eq!((told(&first, "installs Linux"), told(&first, "The guest is set up")), (1, 1), "{first:?}");
    assert!(record().installed && record().id(&disk).is_some());
    assert_eq!(held(&disk, &record()), Ok(Held::Own));
    assert!(read_disk(&disk) == own, "nothing has written to its own disk yet");
    let kept = || Variables::open(fs::read(variables(&disk)).unwrap()).unwrap().variables().unwrap();
    assert!(kept().iter().any(|variable| variable.name == ENTRY), "{first:?}");

    // From then on it starts from its own disk, by the entry that it was given.
    let starts_its_own = || {
        let next = start();
        let problems = next.iter().filter(|event| matches!(event, Event::Problem(_))).count();
        assert_eq!(
            (problems, guest_said(&next, FINISHED), guest_said(&next, GREETING)),
            (0, 0, 1),
            "{next:?}"
        );
        assert_eq!((told(&next, "installs Linux"), told(&next, "The guest is set up")), (0, 0), "{next:?}");
    };
    let set_up = snapshots::take(&disk, "set up", 1, &RealDisks).unwrap();
    starts_its_own();
    assert!(!copy.exists() && record().installer.is_none(), "the installer's disc isn't needed any more");
    let mut written = own.clone();
    written[PLACE..PLACE + WRITTEN.len()].copy_from_slice(WRITTEN.as_bytes());
    assert!(read_disk(&disk) == written);

    // Without its variables it isn't started with new ones. Its snapshot has them, and brings them back.
    fs::remove_file(variables(&disk)).unwrap();
    let refused = start();
    let why = |event: &Event| matches!(event, Event::Problem(said) if said.contains("isn't beside its disk"));
    assert!(guest_said(&refused, "") == 0 && refused.iter().any(why), "{refused:?}");
    snapshots::revert(&disk, set_up, &RealDisks).unwrap();
    assert!(read_disk(&disk) == own);
    starts_its_own();
    assert!(read_disk(&disk) == written);
    // What every machine starts from is as it was, and so is the disk with the installer.
    assert!(fs::read(files_disk(&disk)).unwrap() == installs);
    assert!(fs::read(&new.template).unwrap() == template);
    assert!(!of_hyper_v(&disk).exists());
}

/// What an installer has on the screen, and its colour there.
const ON_SCREEN: &str = "\x1b[?25l\x1b[42m\x1b[2J\x1b[H";
const GREEN: [u8; 3] = [0, 0xaa, 0];

/// An installer as real ones are that weren't started by the files disk's menu: Linux with its console on the
/// screen. On the serial port is only what the firmware shows there for it while it starts.
#[test]
#[ignore = "it takes the six minutes that an installer is waited for"]
fn an_installer_that_is_only_on_the_screen_is_seen_there_and_stopped_after_its_time_on_the_own_vmm() {
    let Some(new) = new_on_the_own_vmm("silent") else { return };
    let (service, name) = (&new.setup.service, &*new.name);
    let mut variables = Variables::open(fs::read(&new.template).unwrap()).unwrap();
    let entry = load_option("Linux", &[], r"initrd=\INITRD console=tty0 panic=-1 efi=debug");
    for (name, data) in [(ENTRY, entry), ("BootOrder", vec![0, 0x0a]), ("Timeout", vec![0, 0])] {
        let time = Time::default();
        let variable = Variable { vendor: GLOBAL, name: name.into(), attributes: KEPT, time, data };
        variables.add(&variable).unwrap();
    }
    fs::write(&new.template, variables.into_file()).unwrap();
    for_every_container(&new.template);

    let [write, pause] = [1, 34];
    let shows = calls(&[(write, &[1, DATA_AT, ON_SCREEN.len() as u64]), (pause, &[])]);
    let shows = initrd(program(&shows, ON_SCREEN.as_bytes()));
    let disk = service.machines().store.disk(name);
    make_disk(&disk, &[0; 512]);
    make_disk(&files_disk(&disk), &fat(&[(PROGRAM, &new.kernel), ("INITRD", &shows)]));

    let started = Instant::now();
    start_and_run(service, name);
    // Its screen is there though it isn't set up.
    assert_eq!(ask(service, Request::View { name: name.into() }), [Answer::Ok]);
    let reach = new.running.reach(&vm_id(name)).unwrap();
    Viewer::open(name, &reach).sees(GREEN);
    let picture = has_a_preview(name, &reach, &new.setup.root);
    if let (Some(keep), Some(picture)) = (std::env::var_os("GUESTHOUSE_TEST_PICTURES"), picture) {
        fs::write(Path::new(&keep).join("during-setup.jpg"), picture).unwrap();
    }

    // A key gives it the whole time again.
    let mut viewer = Viewer::open(name, &reach);
    viewer.sees(GREEN);
    thread::sleep(Duration::from_secs(60).saturating_sub(started.elapsed()));
    const SPACE: u32 = 57;
    viewer.types(SPACE);
    let typed = Instant::now();
    let is_over = || {
        let machines = service.machines().lock();
        machines[name].state == State::Off && machines[name].idle()
    };
    while !is_over() {
        assert!(typed.elapsed() < Duration::from_secs(330), "{:?}", log(service, name));
        thread::sleep(Duration::from_millis(100));
    }
    assert!(typed.elapsed() >= Duration::from_secs(300), "{:?}: {:?}", typed.elapsed(), log(service, name));
    let of_the_firmware = |event: &Event| matches!(event, Event::Guest(line) if line.contains("EFI stub"));
    assert!(log(service, name).iter().any(of_the_firmware), "{:?}", log(service, name));
    let said = problems(service, name);
    assert!(matches!(&said[..], [why] if why.starts_with("The installer has said nothing")), "{said:?}");
    assert!(!Record::load(&disk).unwrap().installed);
    // A bug report has what was said.
    let (reported, missing, _) = super::reports::report(&new.setup, Some(name));
    let events = reported.iter().find(|(name, _)| name == "events.log");
    assert!(events.is_some_and(|(_, text)| text.contains(&said[0])), "{reported:?} {missing:?}");
}
