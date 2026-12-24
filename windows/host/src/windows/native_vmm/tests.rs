//! Windows' own `cmd.exe` stands in for the VMM where only its start and end matter. The last test
//! starts the real one, and has a Linux guest in it.

use super::*;
use crate::events::{Event, Kept};
use crate::native_vmm::PIPES;
use crate::settings::GpuChoice;
use guesthouse_control::VmmBackend;
use guesthouse_hcs::named_pipe;
use guesthouse_tpm::state::Kind;
use needs::{built, for_every_container, skipped, vmm_and_kernel};
use std::fs;
use std::sync::mpsc::RecvTimeoutError;

mod bridge;
mod camera;
mod console;
mod distro;
mod ends;
mod files_disk;
mod guest;
mod keeper;
mod kept;
pub(super) mod needs;
mod partitions;
mod parts;
mod pausing;
mod pictures;
mod plays;
mod shares;
mod ssh;
mod stops;
mod tpm;

/// A folder of the test's own, gone with it.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("gh-vmm-{test}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A stand-in for the VMM that does what `script` says.
    fn stand_in(&self, script: &str) -> Ready {
        let batch = self.path("vmm.cmd");
        fs::write(&batch, format!("@echo off\r\n{script}\r\n")).unwrap();
        Ready {
            name: "guesthouse-test".into(),
            disk: self.path("m.vhdx"),
            guest: Guest::Linux,
            to_set_up: None,
            program: PathBuf::from(std::env::var_os("ComSpec").unwrap()),
            keeper: Keeper::Nothing,
            sound: None,
            camera: None,
            network: None,
            switch: None,
            tpm: None,
            shares: None,
            partitions: None,
            line: vec!["/d".into(), "/c".into(), batch.into()],
            console_log: self.path("console.log"),
            // It has no pipe to answer on.
            patience: Duration::ZERO,
            second_press_after: LIMIT,
            button_first: false,
            silence: None,
            restart_pause: Duration::from_millis(10),
            told: Vec::new(),
            calls: None,
            jail: false,
            has_clipboard: true,
            _new: None,
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Watched {
    kept: Arc<Kept>,
    stop: AtomicBool,
    running: Running,
}

impl Watched {
    fn run(&self, ready: &Ready) -> Result<(), String> {
        let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&self.kept);
        run(ready, &sink, &self.stop, &GuestCtl::new(), &self.running)
    }

    /// A copy, as an assert that fails with the log's lock held would fail whoever tells the log more.
    fn log(&self) -> Vec<Event> {
        self.kept.0.lock().unwrap().clone()
    }

    fn said(&self, event: &Event) -> bool {
        self.log().contains(event)
    }

    /// What each stand-in that `says_its_words` was started with.
    fn starts(&self) -> Vec<String> {
        let words = self.log().into_iter().filter_map(|event| match event {
            Event::Guest(said) => said.strip_prefix("started with ").map(|said| said.trim().to_owned()),
            _ => None,
        });
        words.collect()
    }

    fn wait_for(&self, event: &Event) {
        self.wait_until(|said| said == event);
    }

    fn wait_until(&self, is_it: impl Fn(&Event) -> bool) {
        let started = Instant::now();
        loop {
            let log = self.log();
            if log.iter().any(&is_it) {
                return;
            }
            assert!(started.elapsed() < LIMIT, "{log:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// How long anything here may take, which is far more than it does even on a busy PC.
const LIMIT: Duration = Duration::from_secs(120);
/// How long a whole real guest may.
const GUEST_LIMIT: Duration = Duration::from_secs(300);
const WAITS: &str = "ping -n 900 127.0.0.1 >nul";

/// Waits for what is said to be so, for as long as a busy PC may take.
fn until(what: &str, mut is_so: impl FnMut() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < LIMIT, "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_vmm_that_fails_is_told_with_the_last_it_said() {
    let folder = Folder::new("fails");
    let watched = Watched::default();
    let script = "echo guesthouse-vmm: one 1>&2 & echo guesthouse-vmm: no such disk 1>&2 & exit 1";
    let error = watched.run(&folder.stand_in(script)).unwrap_err();
    assert!(error.contains("no such disk") && error.contains("exit code: 1"), "{error}");
    assert!(watched.running.all().is_empty());
    let error = watched.run(&folder.stand_in("exit 3")).unwrap_err();
    assert!(error.contains("exit code: 3") && error.contains("said nothing"), "{error}");
    let missing = Ready { program: folder.path("no.exe"), ..folder.stand_in("") };
    assert!(watched.run(&missing).unwrap_err().contains("didn't start"));
}

#[test]
fn a_guest_that_restarts_has_the_vmm_started_again() {
    let folder = Folder::new("restarts");
    let watched = Watched::default();
    let mark = folder.path("mark").display().to_string();
    let script = format!("if exist {mark} (exit 0) else (echo x>{mark}& exit {RESTARTS})");
    watched.run(&folder.stand_in(&script)).unwrap();
    assert!(watched.said(&Event::Note("The guest restarts.".into())));
    assert!(watched.said(&Event::Note("The machine stopped.".into())));
}

/// A name used again could be one that somebody waits at by then.
#[test]
fn each_start_of_the_vmm_has_pipes_of_its_own() {
    let folder = Folder::new("names");
    let watched = Watched::default();
    let mark = folder.path("mark").display().to_string();
    let says = says_its_words(&folder);
    let script = format!("{says}\r\nif exist {mark} (exit 0) else (echo x>{mark}& exit {RESTARTS})");
    watched.run(&folder.stand_in(&script)).unwrap();
    let starts = watched.starts();
    assert_eq!(starts.len(), 2, "{starts:?}");
    let pipes = |line: &str| -> Vec<String> {
        line.split(' ').filter(|word| word.starts_with(PIPES)).map(str::to_owned).collect()
    };
    let (first, second) = (pipes(&starts[0]), pipes(&starts[1]));
    assert_eq!((first.len(), second.len()), (4, 4), "{starts:?}");
    assert!(first.iter().all(|pipe| !second.contains(pipe)), "{starts:?}");
}

#[test]
fn what_the_guest_writes_is_followed_and_an_earlier_runs_is_not() {
    let folder = Folder::new("console");
    let watched = Watched::default();
    let console = folder.path("console.log");
    fs::write(&console, "from before\n").unwrap();
    let script = format!("echo hello>>{}& exit 0", console.display());
    watched.run(&folder.stand_in(&script)).unwrap();
    assert!(watched.said(&Event::Guest("hello".into())));
    assert!(!watched.said(&Event::Guest("from before".into())));
}

/// The script of a stand-in that writes what it was started with where the guest's words go.
fn says_its_words(folder: &Folder) -> String {
    format!("echo started with %*>>{}", folder.path("console.log").display())
}

#[test]
fn every_vmm_is_led_to_its_sound_whoever_hears_it_and_that_goes_with_it() {
    let folder = Folder::new("sound");
    // Not even the program needs to be there: a machine learns nothing of what plays it.
    for heard_by in [HeardBy::This, HeardBy::Owner("S-1-5-21-1-2-3-1001".into()), HeardBy::Nobody] {
        let watched = Watched::default();
        let sound = Some((folder.path("no.exe"), heard_by));
        watched.run(&Ready { sound, ..folder.stand_in(&says_its_words(&folder)) }).unwrap();
        let started = watched.starts();
        let (_, pipe) = started[0].split_once("--sound-sock ").unwrap_or_else(|| panic!("{started:?}"));
        assert!(pipe.starts_with(PIPES), "{pipe}");
        assert!(!named_pipe::has_place(pipe), "its sound is still there");
        // It has no control pipe, and that is all that is wrong.
        let wrong = |event: &Event| matches!(event, Event::Problem(said) if !said.contains("control pipe"));
        assert!(!watched.log().iter().any(wrong), "{:?}", watched.log());
    }
    let watched = Watched::default();
    watched.run(&folder.stand_in(&says_its_words(&folder))).unwrap();
    assert!(!watched.starts()[0].contains("--sound-sock"));
}

#[test]
fn a_running_machine_is_stopped_when_asked_twice_and_ended_at_once() {
    let folder = Folder::new("stops");
    let watched = Watched::default();
    let started = Instant::now();
    thread::scope(|scope| {
        let (ready, watched) = (folder.stand_in(WAITS), &watched);
        let ran = scope.spawn(move || watched.run(&ready));
        watched.wait_for(&Event::State(State::Running));
        assert!(watched.running.reach("guesthouse-test").is_some());
        assert!(watched.running.reach("guesthouse-other").is_none());
        watched.stop.store(true, Ordering::SeqCst);
        watched.wait_for(&Event::State(State::Stopping));
        // This one has no pipe to be asked on, which is told, and it goes on.
        watched.wait_until(|event| {
            matches!(event, Event::Problem(said) if said.starts_with("The guest couldn't be asked to shut down"))
        });
        assert!(!ran.is_finished());
        watched.stop.store(true, Ordering::SeqCst);
        assert_eq!(ran.join().unwrap(), Ok(()));
    });

    let watched = Watched::default();
    assert_eq!(watched.running.end("guesthouse-test"), None);
    thread::scope(|scope| {
        let ran = scope.spawn(|| watched.run(&folder.stand_in(WAITS)));
        watched.wait_for(&Event::State(State::Running));
        assert_eq!(watched.running.end("guesthouse-other"), None);
        assert_eq!(watched.running.end("guesthouse-test"), Some(Ok(())));
        assert_eq!(ran.join().unwrap(), Ok(()));
    });
    // Not by themselves.
    assert!(started.elapsed() < Duration::from_secs(600));
}

#[test]
fn a_machine_the_vmm_cannot_run_is_refused_before_anything_starts() {
    let folder = Folder::new("refused");
    let disk = folder.path("win.vhdx");
    fs::write(&disk, b"vhdxfile").unwrap();
    Record { installed: true, ..Record::default() }.save(&disk).unwrap();
    let settings = BootSettings {
        vmm_backend: VmmBackend::Native,
        // Nothing is said of it, as it's never made.
        forwards: vec![guesthouse_control::Forward { host_port: 1, guest_port: 80 }],
        ..BootSettings::new("guesthouse-test", disk)
    };
    let parts = Parts { start: None, ..Parts::in_folder(&folder.0) };
    let watched = Watched { running: Running::with(parts), ..Watched::default() };
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&watched.kept);
    let refused =
        boot(&settings, &HeldShares::default(), sink, Arc::default(), GuestCtl::new(), &watched.running)
            .unwrap_err();
    assert!(refused.contains("can't run this machine yet"), "{refused}");
    let states = [Event::State(State::Starting), Event::State(State::Off)];
    assert_eq!(watched.log(), states);
    assert!(!folder.path("win.console.log").exists());
}

/// The machine doesn't start with a port that it can't have.
#[test]
fn a_forward_that_cannot_be_made_is_left_out() {
    let folder = Folder::new("forwards");
    let disk = folder.path("linux.vhdx");
    fs::write(&disk, b"vhdxfile").unwrap();
    let linux = Record { guest: Guest::Linux, installed: true, ..Record::default() };
    linux.save(&disk).unwrap();
    let listen = || std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = |listener: &std::net::TcpListener| listener.local_addr().unwrap().port();
    let (one, two, taken) = (listen(), listen(), listen());
    let (free, ssh, busy) = (port(&one), port(&two), port(&taken));
    drop((one, two));
    let forward = |host_port, guest_port| guesthouse_control::Forward { host_port, guest_port };
    let settings = BootSettings {
        vmm_backend: VmmBackend::Native,
        gpu: GpuChoice::None,
        network: true,
        ssh_port: Some(ssh),
        forwards: vec![forward(free, 80), forward(busy, 81), forward(ssh, 82)],
        ..BootSettings::new("guesthouse-test", disk)
    };
    let start =
        Start::Kernel { kernel: folder.path("kernel"), initrd: folder.path("initrd"), append: "".into() };
    let vmm = PathBuf::from(std::env::var_os("ComSpec").unwrap());
    let running = Running::with(Parts {
        vmm,
        sound_helper: None,
        camera_helper: None,
        tpm: folder.path("none"),
        folders: folder.path("none"),
        start: Some(start),
        switch: None,
    });
    let ready = ready(&settings, &HeldShares::default(), &running).unwrap();
    let network = ready.network.unwrap();
    assert_eq!(network.forwards, [(ssh, 22), (free, 80)]);
    assert_eq!(network.for_others, [free], "SSH is for this PC alone");
    let [Event::Note(way), Event::Note(leads), Event::Problem(is_busy), Event::Problem(is_ssh)] =
        &ready.told[..]
    else {
        panic!("{:?}", ready.told)
    };
    assert!(way.contains("SSH to it"), "{way}");
    assert!(leads.contains(&format!("Port {free} of this PC leads to port 80 of the guest")), "{leads}");
    assert!(is_busy.contains(&format!("Port {busy} ")) && is_busy.contains("another program"), "{is_busy}");
    assert!(is_ssh.contains(&format!("Port {ssh} ")) && is_ssh.contains("its own SSH"), "{is_ssh}");
    drop(taken);
}

/// The real VMM with a Linux guest that has a raw disk and runs `program`. Nothing where this PC has not
/// all it takes.
fn real(folder: &Folder, program: Vec<u8>) -> Option<Ready> {
    real_with(folder, program, real_settings(folder), None, None)
}

fn real_settings(folder: &Folder) -> BootSettings {
    BootSettings {
        memory_mb: 512,
        processors: 2,
        gpu: GpuChoice::None,
        network: false,
        jail: false,
        vmm_backend: VmmBackend::Native,
        ..BootSettings::new("guesthouse-test-real", folder.path("m.raw"))
    }
}

/// The same machine again, if it was there before. With the program of a TPM it's one with that, as only a
/// machine is that is said to have Windows.
fn real_with(
    folder: &Folder,
    program: Vec<u8>,
    settings: BootSettings,
    sound_helper: Option<PathBuf>,
    tpm: Option<PathBuf>,
) -> Option<Ready> {
    real_holding(folder, program, settings, &HeldShares::default(), sound_helper, tpm)
}

/// And with the folders held that it shares.
fn real_holding(
    folder: &Folder,
    program: Vec<u8>,
    settings: BootSettings,
    held: &HeldShares,
    sound_helper: Option<PathBuf>,
    tpm: Option<PathBuf>,
) -> Option<Ready> {
    let (vmm, kernel) = vmm_and_kernel()?;
    let initrd = folder.path("initrd");
    if !settings.disk.exists() {
        fs::write(&settings.disk, guest::disk()).unwrap();
    }
    fs::write(&initrd, guest::initrd(program)).unwrap();
    let own_kernel = folder.path("kernel");
    fs::write(&own_kernel, fs::read(kernel).unwrap()).unwrap();
    let kernel = own_kernel;
    for installed in [&kernel, &initrd] {
        for_every_container(installed);
    }
    let start = Some(Start::Kernel { kernel, initrd, append: "console=ttyS0 panic=-1".into() });
    let guest = if tpm.is_some() { Guest::Windows } else { Guest::Linux };
    let record = Record { guest, installed: true, ..Record::load(&settings.disk).unwrap() };
    record.save(&settings.disk).unwrap();
    let tpm = tpm.unwrap_or_else(|| folder.path("none"));
    let folders = built(FOLDERS).unwrap_or_else(|| folder.path("none"));
    let camera_helper = built(CAMERA_HELPER);
    let parts = Parts { vmm, sound_helper, camera_helper, tpm, folders, start, switch: None };
    Some(ready(&settings, held, &Running::with(parts)).unwrap())
}

struct Ends<'a>(&'a Watched, &'a str);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.running.end(self.1);
    }
}

/// Runs it with `meanwhile` beside it, and ends it if it takes too long.
fn run_for_a_while(watched: &Watched, ready: &Ready, meanwhile: impl FnOnce()) {
    let (done, wait) = channel::<()>();
    let (ran, late) = thread::scope(|scope| {
        let limit = scope.spawn(move || {
            let late = wait.recv_timeout(GUEST_LIMIT) == Err(RecvTimeoutError::Timeout);
            if late {
                watched.running.end(&ready.name);
            }
            late
        });
        let ran = scope.spawn(move || {
            let ran = watched.run(ready);
            drop(done);
            ran
        });
        // Ended too if this fails.
        let _ends = Ends(watched, &ready.name);
        meanwhile();
        (ran.join().unwrap(), limit.join().unwrap())
    });
    let said = watched.log();
    assert!(!late, "the guest took too long: {said:?}");
    assert_eq!(ran, Ok(()), "{said:?}");
    assert!(said.contains(&Event::Note("The machine stopped.".into())), "{said:?}");
}

#[test]
fn the_real_vmm_runs_a_guest_on_a_raw_disk_to_its_end() {
    let folder = Folder::new("real");
    let Some(ready) = real(&folder, guest::reads_and_writes()) else { return };
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || ());
    assert!(watched.said(&Event::Guest(guest::ON_THE_DISK.trim_end().into())));
    let after = fs::read(folder.path("m.raw")).unwrap();
    assert!(after[guest::WRITES_AT..].starts_with(guest::WRITTEN.as_bytes()));
}

/// In the jail Windows gives the VMM what a guest with virtual machines needs too. `shared/vmm` has a test in which
/// a guest runs one.
#[test]
fn the_real_vmm_runs_a_guest_that_may_have_virtual_machines() {
    if let Err(reason) = whp::can_nest() {
        skipped(&reason);
        return;
    }
    let folder = Folder::new("nested");
    let settings = BootSettings { nested_virtualization: true, ..real_settings(&folder) };
    let Some(ready) = real_with(&folder, guest::reads_and_writes(), settings, None, None) else { return };
    // Together the VMM would refuse them, also on a PC that can give a guest either.
    for expected in [["--nested", "1"], ["--hyperv", "off"]] {
        assert!(ready.line.windows(2).any(|words| words == expected), "{:?}", ready.line);
    }
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || ());
    assert!(watched.said(&Event::Guest(guest::ON_THE_DISK.trim_end().into())));
}

/// A guest that never ends by itself and doesn't mind the power button.
#[test]
fn the_real_vmm_is_asked_on_its_pipe() {
    let folder = Folder::new("asked");
    let Some(ready) = real(&folder, guest::waits()) else { return };
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || {
        watched.wait_for(&Event::State(State::Running));
        watched.wait_for(&Event::Guest(guest::WAITING.trim_end().into()));
        watched.stop.store(true, Ordering::SeqCst);
        watched.wait_for(&Event::State(State::Stopping));
        thread::sleep(POLL * 5);
        watched.stop.store(true, Ordering::SeqCst);
    });
    let said = watched.log();
    assert!(!said.iter().any(|event| matches!(event, Event::Problem(_))), "{said:?}");
}
