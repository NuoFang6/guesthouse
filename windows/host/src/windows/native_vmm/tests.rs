//! Windows' own `cmd.exe` stands in for the VMM where only its start and end matter. The last test
//! starts the real one, and has a Linux guest in it.

use super::*;
use crate::events::{Event, Kept};
use crate::machine::Guest;
use crate::native_vmm::Start;
use crate::settings::GpuChoice;
use guesthouse_control::VmmBackend;
use std::fs;
use std::sync::mpsc::RecvTimeoutError;

mod guest;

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
        Ready {
            name: "guesthouse-test".into(),
            program: PathBuf::from(std::env::var_os("ComSpec").unwrap()),
            line: vec!["/d".into(), "/c".into(), script.into()],
            launch: Launch { start: None, console_log: self.path("console.log"), control_pipe: None },
            jail: false,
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

    fn said(&self, event: &Event) -> bool {
        self.kept.0.lock().unwrap().contains(event)
    }

    fn wait_for(&self, event: &Event) {
        let started = Instant::now();
        while !self.said(event) {
            assert!(started.elapsed() < Duration::from_secs(20), "{:?}", self.kept.0.lock().unwrap());
            thread::sleep(Duration::from_millis(10));
        }
    }
}

const WAITS: &str = "ping -n 60 127.0.0.1 >nul";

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

#[test]
fn a_running_machine_is_stopped_when_asked_twice_and_ended_at_once() {
    let folder = Folder::new("stops");
    let watched = Watched::default();
    let started = Instant::now();
    thread::scope(|scope| {
        let ran = scope.spawn(|| watched.run(&folder.stand_in(WAITS)));
        watched.wait_for(&Event::State(State::Running));
        watched.stop.store(true, Ordering::SeqCst);
        watched.wait_for(&Event::State(State::Stopping));
        // This one has no pipe to be asked on, which is told, and it goes on.
        watched.wait_for(&Event::Problem(
            "The guest couldn't be asked to shut down: this VMM has no control pipe".into(),
        ));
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
    assert!(started.elapsed() < Duration::from_secs(40));
}

#[test]
fn a_machine_the_vmm_cannot_run_is_refused_before_anything_starts() {
    let folder = Folder::new("refused");
    let disk = folder.path("win.vhdx");
    fs::write(&disk, b"vhdxfile").unwrap();
    Record { installed: true, ..Record::default() }.save(&disk).unwrap();
    let settings =
        BootSettings { vmm_backend: VmmBackend::Native, ..BootSettings::new("guesthouse-test", disk) };
    let (watched, stop) = (Watched::default(), Arc::new(AtomicBool::new(false)));
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&watched.kept);
    let refused = boot(&settings, sink, stop, GuestCtl::new(), &watched.running).unwrap_err();
    assert!(refused.contains("can't run this machine yet"), "{refused}");
    let states = [Event::State(State::Starting), Event::State(State::Off)];
    assert_eq!(*watched.kept.0.lock().unwrap(), states);
    assert!(!folder.path("win.console.log").exists());
}

#[test]
fn a_pc_without_the_program_does_not_have_the_vmm() {
    // Nothing is installed beside a test.
    let native = available();
    assert!(!native.available);
    assert!(native.reason.unwrap().contains("isn't installed"));
}

/// Where `cargo build -p guesthouse-vmm` put it, a folder above this test's own, or the one
/// `GUESTHOUSE_TEST_VMM` names.
fn real_vmm() -> Option<PathBuf> {
    let given = std::env::var_os("GUESTHOUSE_TEST_VMM").map(PathBuf::from);
    let test = std::env::current_exe().unwrap();
    let built = || test.ancestors().map(|folder| folder.join(VMM)).find(|program| program.is_file());
    given.or_else(built)
}

/// The kernel that comes with WSL, or the one `GUESTHOUSE_TEST_KERNEL` names.
fn kernel() -> Option<PathBuf> {
    let given = std::env::var_os("GUESTHOUSE_TEST_KERNEL").map(PathBuf::from);
    let wsls = || Some(PathBuf::from(std::env::var_os("ProgramFiles")?).join(r"WSL\tools\kernel"));
    given.or_else(wsls).filter(|kernel| kernel.is_file())
}

/// The real VMM with a Linux guest that has a raw disk and runs `program`. Nothing where this PC has not
/// all it takes.
fn real(folder: &Folder, program: Vec<u8>, control_pipe: Option<String>) -> Option<Ready> {
    let (Some(vmm), Some(kernel), Ok(())) = (real_vmm(), kernel(), whp::available()) else {
        eprintln!("skipped: it needs guesthouse-vmm built, a kernel, and the Windows Hypervisor Platform");
        return None;
    };
    let (disk, initrd) = (folder.path("m.raw"), folder.path("initrd"));
    fs::write(&disk, guest::disk()).unwrap();
    fs::write(&initrd, guest::initrd(program)).unwrap();
    let settings = BootSettings {
        memory_mb: 512,
        processors: 2,
        gpu: GpuChoice::None,
        network: false,
        jail: false,
        vmm_backend: VmmBackend::Native,
        ..BootSettings::new("guesthouse-test-real", disk)
    };
    let launch = Launch {
        start: Some(Start::Kernel { kernel, initrd, append: "console=ttyS0 panic=-1".into() }),
        console_log: folder.path("console.log"),
        control_pipe,
    };
    let record = Record { guest: Guest::Linux, installed: true, ..Record::default() };
    let line = command_line(&settings, &record, &launch).unwrap();
    Some(Ready { name: settings.name, program: vmm, line, launch, jail: settings.jail })
}

/// Runs it with `meanwhile` beside it, and ends it if it takes too long.
fn run_for_a_while(watched: &Watched, ready: &Ready, meanwhile: impl FnOnce()) {
    let (done, wait) = channel::<()>();
    let (ran, late) = thread::scope(|scope| {
        let limit = scope.spawn(move || {
            let late = wait.recv_timeout(Duration::from_secs(90)) == Err(RecvTimeoutError::Timeout);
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
        meanwhile();
        (ran.join().unwrap(), limit.join().unwrap())
    });
    let said = watched.kept.0.lock().unwrap();
    assert!(!late, "the guest took too long: {said:?}");
    assert_eq!(ran, Ok(()), "{said:?}");
    assert!(said.contains(&Event::Note("The machine stopped.".into())), "{said:?}");
}

#[test]
fn the_real_vmm_runs_a_guest_on_a_raw_disk_to_its_end() {
    let folder = Folder::new("real");
    let Some(ready) = real(&folder, guest::reads_and_writes(), None) else { return };
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || ());
    assert!(watched.said(&Event::Guest(guest::ON_THE_DISK.trim_end().into())));
    let after = fs::read(folder.path("m.raw")).unwrap();
    assert!(after[guest::WRITES_AT..].starts_with(guest::WRITTEN.as_bytes()));
}

/// A guest that never ends by itself and doesn't mind the power button.
#[test]
#[ignore = "needs a guesthouse-vmm that takes --vmm-sock on Windows"]
fn the_real_vmm_is_asked_on_its_pipe() {
    let folder = Folder::new("asked");
    let pipe = format!(r"\\.\pipe\guesthouse-test-vmm-{}", serial::pipe_tag().unwrap());
    let Some(ready) = real(&folder, guest::waits(), Some(pipe)) else { return };
    let watched = Watched::default();
    run_for_a_while(&watched, &ready, || {
        watched.wait_for(&Event::State(State::Running));
        watched.wait_for(&Event::Guest(guest::WAITING.trim_end().into()));
        watched.stop.store(true, Ordering::SeqCst);
        watched.wait_for(&Event::State(State::Stopping));
        thread::sleep(POLL * 5);
        watched.stop.store(true, Ordering::SeqCst);
    });
    let said = watched.kept.0.lock().unwrap();
    assert!(!said.iter().any(|event| matches!(event, Event::Problem(_))), "{said:?}");
}
