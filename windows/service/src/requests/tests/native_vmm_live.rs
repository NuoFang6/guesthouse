//! A machine on Guesthouse's own VMM from end to end, as far as that goes without a window and without the
//! service's rights: the service's own code starts the real VMM with a Linux guest, and the viewer's own code
//! sees its screen and types on it. Nothing leaves this PC.

#[path = "../../../../host/src/windows/native_vmm/tests/guest.rs"]
#[allow(dead_code)] // the host's tests have the rest
mod build;
mod guest;

use super::network::{log, start_and_run};
use super::*;
use crate::windows::viewer::own_handoff;
use guesthouse_control::Forward;
use guesthouse_frames_core::Format;
use guesthouse_frames_core::guest_view::{Change, GuestView};
use guesthouse_frames_core::input::Input;
use guesthouse_hcs::hvsock::handoff::Handoff;
use guesthouse_hcs::native_control::NativeControl;
use guesthouse_hcs::{disk, host, whp};
use guesthouse_host_windows::machine::Guest;
use guesthouse_host_windows::native_vmm::Start;
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Reach, Running};
use guesthouse_screen_windows::d3d::Device;
use guesthouse_screen_windows::link::Link;
use guesthouse_vm_control_core::VmmControl;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

const LIMIT: Duration = Duration::from_secs(60);
/// The machine's name, and what the VMM is asked for by.
const NAME: &str = "win";

/// The text console's colours, as blue, green and red.
const BLUE: [u8; 3] = [0xaa, 0, 0];
const RED: [u8; 3] = [0, 0, 0xaa];
const GREEN: [u8; 3] = [0, 0xaa, 0];
/// Linux' keys for the numbers of two of them, and Enter.
const TYPE_RED: u32 = 2;
const TYPE_GREEN: u32 = 3;
const ENTER: u32 = 28;

/// Ends the machine when the test fails too.
struct Ends(Arc<Running>, String);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.end(&self.1);
    }
}

fn wait_for<T>(what: &str, mut is_there: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(there) = is_there() {
            return there;
        }
        assert!(started.elapsed() < LIMIT, "{what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// The viewer without its window.
struct Viewer {
    link: Link,
    view: GuestView,
    device: Device,
    pictures: Vec<ID3D11Texture2D>,
}

impl Viewer {
    /// As the service starts one, which gets the hand-over and nothing else.
    fn open(reach: &Reach) -> Self {
        let record = own_handoff(NAME, reach).record();
        let handoff = Handoff::read_record(&mut record.as_slice()).unwrap().unwrap();
        let format = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
        Self {
            link: Link::open_vmm(&handoff.own_vmm.unwrap(), false).unwrap(),
            view: GuestView::new(vec![format], 60_000, None),
            device: Device::on_preferred_card(None).unwrap(),
            pictures: Vec::new(),
        }
    }

    /// Takes the pictures that have come, and says what colour the last is, if it's of one. An error is a
    /// VMM that has gone.
    fn look(&mut self) -> Result<Option<[u8; 3]>, String> {
        for packet in self.link.take() {
            if let Change::Buffers { handles, .. } = self.view.take(packet?).unwrap() {
                self.pictures = handles.iter().map(|handle| self.device.open(*handle).unwrap()).collect();
                self.link.close_opened(handles.into_iter());
            }
        }
        let mut colour = None;
        if let Some(frame) = self.view.next_frame() {
            let (pixels, width, height) = self.device.pixels(&self.pictures[frame.slot as usize]).unwrap();
            self.view.shown(frame);
            if (width, height) == (guest::WIDTH, guest::HEIGHT) {
                let mut drawn =
                    pixels[..(width * guest::DRAWN * 4) as usize].chunks(4).map(|pixel| &pixel[..3]);
                let first = drawn.next().unwrap();
                colour = drawn.all(|pixel| pixel == first).then(|| first.try_into().unwrap());
            }
        }
        self.link.send(self.view.outgoing()).map_err(|error| error.to_string())?;
        Ok(colour)
    }

    fn sees(&mut self, colour: [u8; 3]) {
        wait_for(&format!("the screen never was {colour:?}"), || {
            self.look().unwrap().filter(|seen| *seen == colour)
        });
    }

    /// Types the number of `colour` until the screen has it. What is typed before the VMM has answered the
    /// viewer goes nowhere, and only the first try can be that early.
    fn turns(&mut self, key: u32, colour: [u8; 3]) {
        let mut typed: Option<Instant> = None;
        wait_for(&format!("the screen never turned {colour:?}"), || {
            if typed.is_none_or(|typed| typed.elapsed() > Duration::from_secs(5)) {
                self.types(key);
                typed = Some(Instant::now());
            }
            self.look().unwrap().filter(|seen| *seen == colour)
        });
    }

    fn types(&mut self, key: u32) {
        for code in [key, ENTER] {
            for down in [true, false] {
                self.view.input(Input::Key { code, down });
            }
        }
        self.link.send(self.view.outgoing()).unwrap();
    }
}

/// What a program at `port` of this PC hears from the guest, or `None` if it hears nothing for `patience`.
fn hears(port: u16, patience: Duration) -> Option<Vec<u8>> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream.set_read_timeout(Some(patience)).unwrap();
    let mut heard = Vec::new();
    match stream.read_to_end(&mut heard) {
        Ok(_) => Some(heard),
        Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => None,
        Err(error) => panic!("{error}"),
    }
}

/// The viewer's own program as the service starts it for the app's small picture of the machine, the one way it
/// has no window. It keeps that and its log in `folder`.
fn has_a_preview(reach: &Reach, folder: &Path) {
    let Some(program) = built("guesthouse-viewer.exe") else {
        eprintln!("without the viewer's program, as it isn't built");
        return;
    };
    let mut command = Command::new(program);
    let mut viewer =
        command.arg("--snapshot").env("LOCALAPPDATA", folder).stdin(Stdio::piped()).spawn().unwrap();
    viewer.stdin.take().unwrap().write_all(&own_handoff(NAME, reach).record()).unwrap();
    // It gives up by itself.
    assert!(viewer.wait().unwrap().success());
    let picture = fs::read(folder.join(format!(r"Guesthouse\previews\{NAME}.jpg"))).unwrap();
    assert!(picture.starts_with(&[0xff, 0xd8]), "{picture:?}");
}

/// Two ports that nothing on this PC has now.
fn free_ports() -> [u16; 2] {
    let taken = [0, 0].map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());
    taken.map(|listener| listener.local_addr().unwrap().port())
}

/// Where `cargo build` put a program of ours: a folder above this test's own.
fn built(program: &str) -> Option<PathBuf> {
    let test = std::env::current_exe().unwrap();
    test.ancestors().map(|folder| folder.join(program)).find(|program| program.is_file())
}

#[test]
fn a_machine_is_seen_and_typed_at_paused_stopped_and_started_again_on_the_own_vmm() {
    let vmm =
        std::env::var_os("GUESTHOUSE_TEST_VMM").map(PathBuf::from).or_else(|| built("guesthouse-vmm.exe"));
    let given = std::env::var_os("GUESTHOUSE_TEST_KERNEL").map(PathBuf::from);
    let kernel =
        given.or_else(|| Some(PathBuf::from(std::env::var_os("ProgramFiles")?).join(r"WSL\tools\kernel")));
    let kernel = kernel.and_then(|kernel| fs::read(kernel).ok());
    let (Some(vmm), Some(kernel), Ok(()), false) = (vmm, kernel, whp::available(), host::is_elevated())
    else {
        eprintln!("skipped: it needs guesthouse-vmm built, a kernel, and the Windows Hypervisor Platform");
        return;
    };

    let files = std::env::temp_dir().join(format!("gh-requests-native-live-{}", std::process::id()));
    let start = Start::Kernel {
        kernel: files.join("kernel"),
        initrd: files.join("initrd"),
        append: guest::command_line(),
    };
    let parts = Parts { vmm, sound_helper: built("guesthouse-kosm-helper.exe"), start: Some(start) };
    let running = Arc::new(Running::with(parts));
    let boots: Box<Boots> = {
        let running = Arc::clone(&running);
        Box::new(move |settings, sink, stop, ctl| {
            let settings = BootSettings { jail: false, ..settings.clone() };
            native_vmm::boot(&settings, sink, stop, ctl, &running)
        })
    };
    let work = Pretend {
        native_vmm: NativeVmm { available: true, reason: None },
        linux_installer: Some(files.join("image.iso")),
        boots: Some(boots),
        ..Pretend::default()
    };
    let setup = setup("native-live", work);
    assert_eq!(setup.root, files);
    fs::write(files.join("kernel"), guest::with_a_screen(kernel)).unwrap();
    fs::write(files.join("initrd"), guest::files()).unwrap();

    let service = &setup.service;
    let machine = NewMachine { card: Card::None, ..new_machine(&setup, NAME) };
    assert_eq!(ask(service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    let [ssh, web] = free_ports();
    let settings = MachineSettings {
        forwards: vec![Forward { host_port: web, guest_port: guest::PORT }],
        vmm_backend: VmmBackend::Native,
        ..hardware(2048, Card::None)
    };
    assert_eq!(change(service, settings), [Answer::Ok]);
    service.machines().lock().get_mut(NAME).unwrap().settings.ssh_port = Some(ssh);
    // What a set-up machine has, in place of what the pretended setup made.
    let store = &service.machines().store;
    let disk = store.disk(NAME);
    fs::remove_file(&disk).unwrap();
    disk::create_vhdx(&disk, 1 << 30).unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
    let id = vm_id(NAME);
    let _ends = Ends(Arc::clone(&running), id.clone());

    // It starts blue. A forward and SSH's port lead to it, and its card has the machine's address.
    start_and_run(service, NAME);
    let first = running.reach(&id).unwrap();
    let mut viewer = Viewer::open(&first);
    viewer.sees(BLUE);
    wait_for("the guest never listened", || {
        log(service, NAME).contains(&Event::Guest(guest::LISTENS.into())).then_some(())
    });
    let card = Record::load(&disk).unwrap().mac.unwrap();
    let card = card.split('-').map(|byte| u8::from_str_radix(byte, 16).unwrap());
    let answer: Vec<u8> = guest::ANSWER.bytes().chain(card).collect();
    for port in [ssh, web] {
        assert_eq!(hears(port, LIMIT).as_ref(), Some(&answer));
    }

    viewer.turns(TYPE_RED, RED);

    // Paused it does nothing, and a new window still sees it. What is typed at it then is lost.
    let control = NativeControl::new(&first.pipes.control, first.process);
    control.stop().unwrap();
    assert_eq!(control.is_running().unwrap(), Some(false));
    assert_eq!(hears(web, Duration::from_millis(500)), None);
    drop(viewer);
    has_a_preview(&first, &files);
    let mut viewer = Viewer::open(&first);
    viewer.sees(RED);
    viewer.types(TYPE_GREEN);
    // Time for it to get there, as it would count once the guest goes on.
    thread::sleep(Duration::from_millis(500));
    control.cont().unwrap();
    assert_eq!(control.is_running().unwrap(), Some(true));
    assert_eq!(hears(web, LIMIT).as_ref(), Some(&answer));
    thread::sleep(Duration::from_millis(500));
    let seen = viewer.look().unwrap();
    assert!(seen.is_none_or(|seen| seen == RED), "{seen:?}");
    viewer.turns(TYPE_GREEN, GREEN);

    // It doesn't mind being asked to shut down, so it's asked twice.
    let stop = || {
        ask(service, Request::Stop { name: NAME.into() });
        super::wait_for(service, NAME, State::Stopping);
        ask(service, Request::Stop { name: NAME.into() });
        wait_for("it never stopped", || {
            let machines = service.machines().lock();
            (machines[NAME].state == State::Off && machines[NAME].idle()).then_some(())
        });
    };
    stop();
    assert_eq!(running.reach(&id), None);
    wait_for("the window still waits for a VMM that has gone", || viewer.look().err());
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, web)).is_err(), "something still has its port");

    // On a snapshot of its disk it has the colour it was left with.
    let parent = disk.with_file_name("parent.vhdx");
    fs::rename(&disk, &parent).unwrap();
    disk::create_differencing_vhdx(&disk, &parent).unwrap();
    let kept = fs::read(&parent).unwrap();
    start_and_run(service, NAME);
    let second = running.reach(&id).unwrap();
    assert!(second.process != first.process && second.pipes != first.pipes);
    let mut viewer = Viewer::open(&second);
    viewer.sees(GREEN);
    viewer.turns(TYPE_RED, RED);
    assert_eq!(hears(ssh, LIMIT).as_ref(), Some(&answer));
    stop();
    assert!(fs::read(&parent).unwrap() == kept, "the snapshot was written to");

    let problems = network::problems(service, NAME);
    assert_eq!(problems, [""; 0]);
}
