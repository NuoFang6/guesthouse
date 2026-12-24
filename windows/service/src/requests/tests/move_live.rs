//! A Linux machine that Hyper-V has set up is moved to Guesthouse's own VMM, starts there from its own disk, and goes
//! back. What Hyper-V leaves is made here: nothing of Hyper-V's is started, and no machine of this PC's is looked at.
//! It needs what `new_machine_live` needs, and is skipped without it.

use super::native_vmm_live::needs::{skipped, vmm_and_kernel};
use super::native_vmm_live::own_name;
use super::network::log;
use super::new_machine_live::efi::{EfiProgram, PROGRAM, fat, load_option, utf16};
use super::new_machine_live::{
    DISK, GREETING, LIMIT, PLACE, WRITTEN, first_files, install_firmware, make_disk, read_disk,
};
use super::*;
use guesthouse_firmware_store::{BOOT_SERVICE, GLOBAL, NON_VOLATILE, RUNTIME, Store as Variables};
use guesthouse_host_windows::firmware_state::{Held, held, of_hyper_v, variables};
use guesthouse_host_windows::moving_over::{self, New};
use guesthouse_host_windows::record::files_disk;
use guesthouse_host_windows::windows::RealDisks;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Running};
use std::sync::LazyLock;
use std::time::Instant;

static NAME: LazyLock<String> = LazyLock::new(|| own_name("move"));
/// The entry of the system on the disk, which only that system knows how to make.
const ENTRY: &str = "Boot0A00";
/// Where that starts it from. The name is as long as the one it takes the place of.
const FOLDER: &str = "TUX0";

/// Where a firmware looks that has no entry. As the boot loaders of distributions do there, it makes the entry of the
/// system on this disk again, and restarts.
fn loader() -> Vec<u8> {
    const KEPT: u32 = NON_VOLATILE | BOOT_SERVICE | RUNTIME;
    // The first disk, in the second place on the PC's first bus.
    let bus = [2, 1, 12, 0, 0xd0, 0x41, 0x03, 0x0a, 0, 0, 0, 0];
    let disk = [&bus[..], &[1, 1, 6, 0, 0, 2]].concat();
    let mut entry = load_option("Linux", &disk, r"initrd=\INITRD console=ttyS0 panic=-1 quiet");
    let name = |folder: &str| utf16(&format!(r"\{folder}\"))[..12].to_vec();
    let at = entry.windows(12).position(|bytes| bytes == name("BOOT")).unwrap();
    entry[at..at + 12].copy_from_slice(&name(FOLDER));
    let mut program = EfiProgram::new();
    let (at, order, again) = (program.put(&entry), program.put(&[0, 0x0a]), program.put(&[0]));
    program.variable(EfiProgram::SET, ENTRY, GLOBAL, KEPT, entry.len() as u32, at);
    program.variable(EfiProgram::SET, "BootOrder", GLOBAL, KEPT, 2, order);
    program.reset_until(again, 1);
    program.file()
}

/// A Linux machine as Hyper-V leaves it.
struct Moved {
    setup: Setup,
    disk: PathBuf,
    firmware: PathBuf,
    running: Arc<Running>,
}

/// Ends the machine when a test fails too.
impl Drop for Moved {
    fn drop(&mut self) {
        self.running.end(&vm_id(&NAME));
    }
}

/// What only Hyper-V reads.
const HYPER_VS: &[u8] = b"Hyper-V's";

impl Moved {
    /// It's set up, has a file of Hyper-V's, and a files disk that starts nothing, as at each start. Its own has `contents`.
    fn new(test: &str, vmm: PathBuf, contents: &[u8]) -> Option<Self> {
        let Some(built) = std::env::var_os("GUESTHOUSE_TEST_FIRMWARE").map(PathBuf::from) else {
            skipped("GUESTHOUSE_TEST_FIRMWARE doesn't name a built firmware");
            return None;
        };
        let files = std::env::temp_dir().join(format!("gh-requests-{test}-{}", std::process::id()));
        let installed = files.join("installed");
        let parts =
            Parts { vmm, sound_helper: None, tpm: files.join("none"), ..Parts::in_folder(&installed) };
        let running = Arc::new(Running::with(parts));
        let runs = Arc::clone(&running);
        let boots: Box<Boots> = Box::new(move |settings, sink, stop, ctl| {
            // Other tests with a guest may run now, and all of them choose the same port.
            let settings = BootSettings { jail: false, ssh_port: None, ..settings.clone() };
            native_vmm::boot(&settings, &HeldShares::default(), sink, stop, ctl, &runs)
        });
        let work = Pretend {
            native_vmm: NativeVmm { available: true, reason: None },
            linux_installer: Some(files.join("image.iso")),
            boots: Some(boots),
            ..Pretend::default()
        };
        let setup = setup(test, work);
        assert_eq!(setup.root, files);
        let firmware = installed.join("firmware");
        install_firmware(&built, &firmware);
        fs::write(files.join("image.iso"), [0; 4096]).unwrap();
        let machine = NewMachine { card: Card::None, ..new_machine(&setup, &NAME) };
        let made = ask(&setup.service, Request::Create { machine });
        assert_eq!(made.last(), Some(&Answer::Done { reason: None }));

        let disk = setup.service.machines().store.disk(&NAME);
        make_disk(&disk, contents);
        make_disk(&files_disk(&disk), &fat(&[("README", b"Guesthouse's")]));
        fs::write(of_hyper_v(&disk), HYPER_VS).unwrap();
        let mac = Some("00-15-5D-00-00-01".into());
        let record = Record::load(&disk).unwrap();
        Record { installed: true, installer: None, mac, ..record }.save(&disk).unwrap();
        Some(Moved { setup, disk, firmware, running })
    }

    fn move_over(&self) {
        let variables = fs::read(self.firmware.join("OVMF_VARS.fd")).unwrap();
        let new = New { variables, make_tpm: &|_: &Path| unreachable!("Linux has no TPM") };
        moving_over::move_over(&self.disk, false, true, new, 1, &RealDisks).unwrap();
    }

    fn put_on(&self, vmm_backend: VmmBackend) -> Vec<Answer> {
        let settings = MachineSettings { vmm_backend, ..hardware(2048, Card::None) };
        ask(&self.setup.service, Request::Change { name: NAME.clone(), settings })
    }

    /// Starts it, and says what happened until it was off again or `is_over`.
    fn start(&self, is_over: impl Fn() -> bool) -> Vec<Event> {
        let service = &self.setup.service;
        let before = log(service, &NAME).len();
        assert_eq!(ask(service, Request::Start { name: NAME.clone() }), [Answer::Ok]);
        let started = Instant::now();
        let is_off = || {
            let machines = service.machines().lock();
            machines[NAME.as_str()].state == State::Off && machines[NAME.as_str()].idle()
        };
        while !is_off() {
            if is_over() {
                self.running.end(&vm_id(&NAME));
            }
            assert!(started.elapsed() < LIMIT, "{:?}", log(service, &NAME));
            thread::sleep(Duration::from_millis(20));
        }
        log(service, &NAME).split_off(before)
    }

    fn held(&self) -> Held {
        held(&self.disk, &Record::load(&self.disk).unwrap()).unwrap()
    }
}

fn said(log: &[Event], line: &str) -> usize {
    log.iter().filter(|event| matches!(event, Event::Guest(said) if said.contains(line))).count()
}

#[test]
fn a_linux_machine_from_hyper_v_starts_on_the_own_vmm_and_goes_back() {
    let Some((vmm, kernel)) = vmm_and_kernel() else { return };
    let (kernel, path) = (fs::read(kernel).unwrap(), PROGRAM.replacen("BOOT", FOLDER, 1));
    let mut own = fat(&[(PROGRAM, &loader()), (&path, &kernel), ("INITRD", &first_files())]);
    let Some(m) = Moved::new("move-live", vmm, &own) else { return };
    own.resize(DISK, 0);

    assert!(matches!(&m.put_on(VmmBackend::Native)[..], [Answer::Refused { .. }]));
    m.move_over();
    assert_eq!(m.put_on(VmmBackend::Native), [Answer::Ok]);
    let mut written = own.clone();
    written[PLACE..PLACE + WRITTEN.len()].copy_from_slice(WRITTEN.as_bytes());
    // At first by what is on its disk, which makes its entry again, and then by that.
    for _ in 0..2 {
        let log = m.start(|| false);
        assert_eq!(said(&log, GREETING), 1, "{log:?}");
        assert!(!log.iter().any(|event| matches!(event, Event::Problem(_))), "{log:?}");
        assert!(read_disk(&m.disk) == written);
        let kept = Variables::open(fs::read(variables(&m.disk)).unwrap()).unwrap().variables().unwrap();
        assert!(kept.iter().any(|variable| variable.name == ENTRY), "{log:?}");
        assert_eq!((m.held(), fs::read(of_hyper_v(&m.disk)).unwrap()), (Held::Own, HYPER_VS.to_vec()));
    }

    moving_over::go_back(&m.disk, &RealDisks).unwrap();
    assert_eq!((m.held(), fs::read(of_hyper_v(&m.disk)).unwrap()), (Held::HyperV, HYPER_VS.to_vec()));
    assert!(read_disk(&m.disk) == own, "it's as it was before the move");
    assert!(!variables(&m.disk).exists());
    assert_eq!(m.put_on(VmmBackend::HyperV), [Answer::Ok]);
}

/// Its system isn't where the firmware looks.
#[test]
fn a_moved_machine_that_does_not_start_goes_back_as_it_was() {
    let Some((vmm, _)) = vmm_and_kernel() else { return };
    let mut own = fat(&[("INITRD", b"no loader")]);
    let Some(m) = Moved::new("move-live-none", vmm, &own) else { return };
    own.resize(DISK, 0);
    m.move_over();
    assert_eq!(m.put_on(VmmBackend::Native), [Answer::Ok]);
    // The firmware looks at everything that it could start before it says this, and goes on waiting.
    let console = m.disk.with_extension("console.log");
    let gives_up = || {
        let said = fs::read(&console).unwrap_or_default();
        String::from_utf8_lossy(&said).contains("No bootable option or device was found")
    };
    let log = m.start(gives_up);
    assert!(gives_up(), "{log:?}");
    assert!(read_disk(&m.disk) == own);
    moving_over::go_back(&m.disk, &RealDisks).unwrap();
    assert_eq!(m.held(), Held::HyperV);
}
