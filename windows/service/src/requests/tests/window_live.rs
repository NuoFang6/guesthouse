//! A window through the restarts of a real guest, each of which takes another VMM. It's the service's side of it: what
//! the window is given is put into this process, and nothing draws it. Nothing leaves this PC.
//!
//! The VMM restarts a guest in place if it can. It can't if the kernel's file is damaged at that moment, so it is from
//! when the guest runs, and it's whole again before the next VMM starts.

use super::native_vmm_live::build::{DATA_AT, WAITING, calls, initrd, program};
use super::native_vmm_live::needs::{for_every_container, vmm_and_kernel};
use super::native_vmm_live::own_name;
use super::*;
use crate::windows::viewer::{OpenVmm, follow};
use guesthouse_host_windows::events::{Kept, Sink};
use guesthouse_host_windows::native_vmm::Start;
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::settings::GpuChoice;
use guesthouse_host_windows::windows::native_vmm::{self, Now, Parts, Running};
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

#[test]
fn a_window_is_given_each_vmm_that_a_real_guest_restarts_in_until_the_machine_stops() {
    let Some((vmm, kernel)) = vmm_and_kernel() else { return };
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
    let parts = Parts { vmm, sound_helper: None, tpm: files.join("none"), start };
    let running = Arc::new(Running::with(parts));
    let ends = Ends(files.clone(), Arc::clone(&running));
    let disk = files.join("m.vhdx");
    guesthouse_hcs::disk::create_vhdx(&disk, 1 << 30).unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
    let settings = BootSettings {
        memory_mb: 512,
        processors: 2,
        gpu: GpuChoice::None,
        network: false,
        jail: false,
        vmm_backend: VmmBackend::Native,
        ..BootSettings::new(&NAME, disk)
    };

    let sink = Arc::new(Damages { kept: Kept::default(), kernel: own_kernel });
    let kept = &sink.kept;
    let booted = {
        let (running, sink) = (Arc::clone(&running), Arc::<Damages>::clone(&sink));
        thread::spawn(move || native_vmm::boot(&settings, sink, Arc::default(), GuestCtl::new(), &running))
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
    drop(OpenVmm::open(&NAME, &first, false).unwrap());

    let given = Mutex::new(vec![first.pipes.frames.clone()]);
    let opened = Mutex::new(String::new());
    follow(
        first.pipes.frames.clone(),
        || {
            in_time();
            thread::sleep(Duration::from_millis(200));
            false
        },
        || running.now(&run),
        |reach| {
            let vmm = OpenVmm::open(&NAME, reach, false)?;
            opened.lock().unwrap().clone_from(&reach.pipes.frames);
            Ok(vmm)
        },
        |vmm| {
            vmm.put_into(&NAME, std::process::id())?;
            let mut given = given.lock().unwrap();
            given.push(opened.lock().unwrap().clone());
            // It's stopped once its guest has restarted twice.
            if given.len() == 3 {
                running.end(&NAME);
            }
            Ok(())
        },
        |error| println!("tried again after: {error}"),
    );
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
