//! A window through the restarts of a real guest, each of which takes another VMM. It's the service's side of it: what
//! the window is given is put into this process, and nothing draws it. Nothing leaves this PC. Each VMM has its sound, its
//! camera and its way to the guest from other devices beside it too. The guest plays and films nothing, so neither
//! helper starts, and this PC's camera stays off.
//!
//! The VMM restarts a guest in place if it can. It can't if the kernel's file is damaged at that moment, so it is from
//! when the guest runs, and it's whole again before the next VMM starts.

use super::native_vmm_live::build::{DATA_AT, WAITING, calls, initrd, program};
use super::native_vmm_live::needs::{built, for_every_container, skipped, vmm_and_kernel};
use super::native_vmm_live::own_name;
use super::*;
use crate::windows::viewer::{Gets, OpenVmm, Window, follow};
use guesthouse_hcs::hvsock::handoff::OwnVmm;
use guesthouse_hcs::named_pipe::has_place;
use guesthouse_hcs::serial::SerialPort;
use guesthouse_host_windows::events::{Kept, Sink};
use guesthouse_host_windows::native_vmm::{HeldShares, Start};
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::settings::GpuChoice;
use guesthouse_host_windows::windows::native_vmm::{self, Now, Parts, Reach, Run, Running};
use std::io::{Seek, SeekFrom, Write};
use std::sync::LazyLock;

static NAME: LazyLock<String> = LazyLock::new(|| own_name("window"));
const LIMIT: Duration = Duration::from_secs(180);

/// Says [`WAITING`], waits a few seconds and restarts.
fn restarts() -> Vec<u8> {
    let [write, nanosleep, reboot] = [1, 35, 169];
    const RESTART: u64 = 0x0123_4567;
    let mut data: Vec<u8> = [5u64, 0].into_iter().flat_map(u64::to_le_bytes).collect();
    let words = DATA_AT + data.len() as u64;
    data.extend(WAITING.as_bytes());
    let code = calls(&[
        (write, &[1, words, WAITING.len() as u64]),
        (nanosleep, &[DATA_AT, 0]),
        (reboot, &[0xfee1_dead, 672_274_793, RESTART]),
    ]);
    program(&code, &data)
}

/// The words in a kernel's file by which a loader knows it.
const MAGIC_AT: u64 = 0x202;
const MAGIC: &[u8; 4] = b"HdrS";

fn write_magic(kernel: &Path, magic: &[u8; 4]) {
    let mut file = fs::File::options().write(true).open(kernel).unwrap();
    file.seek(SeekFrom::Start(MAGIC_AT)).unwrap();
    file.write_all(magic).unwrap();
}

/// Keeps what is said. It damages the kernel once a guest runs from it, and repairs it once the VMM has ended, which is
/// said before the next one starts.
struct Damages {
    kept: Kept,
    kernel: PathBuf,
}

impl Sink for Damages {
    fn event(&self, event: Event) {
        if event == Event::Guest(WAITING.trim_end().into()) {
            write_magic(&self.kernel, b"gone");
        } else if event == Event::Note("The guest restarts.".into()) {
            write_magic(&self.kernel, MAGIC);
        }
        self.kept.event(event);
    }
}

/// Its folder, which goes with it, and the machine, which ends when the test fails too.
struct Ends(PathBuf, Arc<Running>);

impl Drop for Ends {
    fn drop(&mut self) {
        self.1.end(&NAME);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The window, whose machine is stopped once its guest has restarted twice.
struct OfTest<'a> {
    running: &'a Running,
    run: Run,
    kept: &'a Kept,
    started: Instant,
    /// The names of the pipes with the pictures.
    given: Mutex<Vec<String>>,
}

impl OfTest<'_> {
    fn in_time(&self) {
        assert!(self.started.elapsed() < LIMIT, "{:?}", self.kept.0.lock().unwrap());
    }
}

/// Whether the VMM has its end of the pipe that the service serves for a helper.
fn is_taken(pipe: &str) -> bool {
    let pipes = fs::read_dir(r"\\.\pipe\").unwrap();
    let is_there = pipes.flatten().any(|found| pipe.ends_with(&*found.file_name().to_string_lossy()));
    is_there && !has_place(pipe)
}

fn has_all_beside(reach: &Reach) {
    assert!(reach.view.is_some(), "other devices reach it");
    let started = Instant::now();
    for pipe in [&reach.pipes.sound, &reach.pipes.camera] {
        while !is_taken(pipe) {
            assert!(started.elapsed() < LIMIT, "the VMM never takes {pipe}");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Window for OfTest<'_> {
    type Vmm = (OpenVmm, String);
    type Input = SerialPort;

    fn has_closed(&self) -> bool {
        self.in_time();
        thread::sleep(Duration::from_millis(200));
        false
    }

    fn now(&self) -> Now {
        self.running.now(&self.run)
    }

    fn open(&self, reach: &Reach) -> Result<Self::Vmm, String> {
        has_all_beside(reach);
        Ok((OpenVmm::open(&NAME, reach, Gets::InputAndClipboard)?, reach.pipes.frames.clone()))
    }

    fn give(&self, (vmm, frames): Self::Vmm) -> Result<Option<SerialPort>, String> {
        let (handoff, input) = vmm.put_into(&NAME, std::process::id())?;
        // The guest has no helper for it, so nothing is copied.
        let own_vmm = handoff.own_vmm;
        let has_clipboard =
            matches!(own_vmm, Some(OwnVmm::Open { clipboard: Some(_), machine: Some(_), .. }));
        assert!(has_clipboard, "{own_vmm:?}");
        assert!(input.as_ref().is_some_and(|input| !input.has_ended()), "it can be typed into");
        let mut given = self.given.lock().unwrap();
        given.push(frames);
        if given.len() == 3 {
            self.running.end(&NAME);
        }
        Ok(input)
    }

    fn has_ended(&self, input: &SerialPort) -> bool {
        input.has_ended()
    }

    fn open_input(&self, _: &Reach) -> Result<SerialPort, String> {
        Err("this VMM is about to end".into())
    }

    fn give_input(&self, _: &SerialPort) -> Result<(), String> {
        unreachable!("none is opened")
    }

    fn log(&self, what: &str) {
        println!("{what}");
    }
}

#[test]
fn a_window_is_given_each_vmm_that_a_real_guest_restarts_in_until_the_machine_stops() {
    let Some((vmm, kernel)) = vmm_and_kernel() else { return };
    let helpers = ["guesthouse-kosm-helper.exe", "guesthouse-camera-helper.exe"].map(built);
    if helpers.iter().any(Option::is_none) {
        return skipped("the sound's and the camera's helpers aren't built");
    }
    let [sound_helper, camera_helper] = helpers;
    let files = std::env::temp_dir().join(format!("gh-window-live-{}", std::process::id()));
    fs::create_dir_all(&files).unwrap();
    let (own_kernel, own_initrd) = (files.join("kernel"), files.join("initrd"));
    fs::write(&own_kernel, fs::read(kernel).unwrap()).unwrap();
    fs::write(&own_initrd, initrd(restarts())).unwrap();
    for installed in [&own_kernel, &own_initrd] {
        for_every_container(installed);
    }
    let append = "console=ttyS0 panic=-1 quiet".into();
    let start = Some(Start::Kernel { kernel: own_kernel.clone(), initrd: own_initrd, append });
    let parts = Parts {
        vmm,
        sound_helper,
        camera_helper,
        tpm: files.join("none"),
        folders: files.join("none"),
        switch: None,
        start,
    };
    let running = Arc::new(Running::with(parts));
    let ends = Ends(files.clone(), Arc::clone(&running));
    let disk = files.join("m.vhdx");
    guesthouse_hcs::disk::create_vhdx(&disk, 1 << 30).unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
    let settings = BootSettings {
        memory_mb: 512,
        processors: 2,
        gpu: GpuChoice::None,
        network: true,
        camera: true,
        jail: false,
        vmm_backend: VmmBackend::Native,
        ..BootSettings::new(&NAME, disk)
    };

    let sink = Arc::new(Damages { kept: Kept::default(), kernel: own_kernel });
    let kept = &sink.kept;
    let booted = {
        let (running, sink) = (Arc::clone(&running), Arc::<Damages>::clone(&sink));
        thread::spawn(move || {
            native_vmm::boot(
                &settings,
                &HeldShares::default(),
                sink,
                Arc::default(),
                GuestCtl::new(),
                &running,
            )
        })
    };
    let started = Instant::now();
    let in_time = || assert!(started.elapsed() < LIMIT, "{:?}", kept.0.lock().unwrap());
    let (run, first) = loop {
        in_time();
        if let Some(run) = running.run(&NAME)
            && let Now::Runs(reach) = running.now(&run)
        {
            break (run, reach);
        }
        thread::sleep(Duration::from_millis(20));
    };
    // Without that the VMM would draw with the graphics card.
    assert!(first.memory.is_some());
    has_all_beside(&first);
    drop(OpenVmm::open(&NAME, &first, Gets::InputAndClipboard).unwrap());

    let frames = first.pipes.frames.clone();
    let given = Mutex::new(vec![frames.clone()]);
    let window = OfTest { running: &running, run, kept, started, given };
    follow(&window, frames, None);
    let given = window.given;
    // The window's input closes now, as the machine has stopped.
    let ran = booted.join().unwrap();
    drop(ends);
    let said = kept.0.lock().unwrap();
    assert_eq!(ran, Ok(()), "{said:?}");
    let restarts = said.iter().filter(|event| **event == Event::Note("The guest restarts.".into())).count();
    assert_eq!(restarts, 2, "{said:?}");
    let mut given = given.into_inner().unwrap();
    assert_eq!(given.len(), 3);
    given.sort();
    given.dedup();
    assert_eq!(given.len(), 3, "each VMM has pipes of its own");
}
