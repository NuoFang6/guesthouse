//! A machine on Guesthouse's own VMM from end to end, as far as that goes without a window and without the
//! service's rights: the service's own code starts the real VMM with a Linux guest in its jail, and the viewer's
//! own code sees its screen and types on it, which takes no graphics card. Nothing leaves this PC.

#[path = "../../../../host/src/windows/native_vmm/tests/guest.rs"]
#[allow(dead_code)] // the host's tests have the rest
pub(super) mod build;
mod copy;
pub(super) mod guest;
#[path = "../../../../host/src/windows/native_vmm/tests/needs.rs"]
pub(super) mod needs;

use super::network::{log, start_and_run};
use super::*;
use crate::windows::viewer::{Gets, own_handoff};
use guesthouse_control::Forward;
use guesthouse_frames_core::Format;
use guesthouse_frames_core::guest_view::{Change, GuestView};
use guesthouse_frames_core::input::Input;
use guesthouse_hcs::disk;
use guesthouse_hcs::hvsock::handoff::{Handoff, OwnVmm};
use guesthouse_hcs::native_control::NativeControl;
use guesthouse_hcs::serial::{SerialPort, Server};
use guesthouse_host_windows::machine::Guest;
use guesthouse_host_windows::native_vmm::Start;
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::snapshots;
use guesthouse_host_windows::windows::RealDisks;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Reach, Running};
use guesthouse_screen_windows::link::Link;
use guesthouse_vm_control_core::VmmControl;
use needs::{built, for_every_container, skipped, vmm_and_kernel};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::Instant;

/// How long each step may take, which is far more than it does even on a busy PC.
const LIMIT: Duration = Duration::from_secs(180);

/// A name for a test's machine that nobody's own has. A start ends what runs under its machine's name, whoever
/// started it.
pub(super) fn own_name(test: &str) -> String {
    format!("test-{test}-{}", std::process::id())
}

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
pub(super) struct Viewer {
    link: Link,
    view: GuestView,
    /// Where the VMM's pictures are in its memory.
    places: Vec<u64>,
}

impl Viewer {
    /// As the service starts one, which gets the hand-over and nothing else.
    pub(super) fn open(name: &str, reach: &Reach) -> Self {
        let record = own_handoff(name, reach, std::process::id(), Gets::Input).unwrap().0.record();
        let handoff = Handoff::read_record(&mut record.as_slice()).unwrap().unwrap();
        let format = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
        Self {
            link: Link::open_vmm(handoff.own_vmm.unwrap(), false).unwrap(),
            view: GuestView::new(vec![format], 60_000, None),
            places: Vec::new(),
        }
    }

    /// Takes the pictures that have come, and says what colour the last is, if it's of one. An error is a
    /// VMM that has gone.
    fn look(&mut self) -> Result<Option<[u8; 3]>, String> {
        for packet in self.link.take() {
            if let Change::Buffers { handles, .. } = self.view.take(packet?).unwrap() {
                self.places = handles;
            }
        }
        let mut colour = None;
        if let Some(frame) = self.view.next_frame() {
            let picture = frame.descriptor;
            let place = self.places[frame.slot as usize];
            let pixels = self.link.memory().unwrap().copy(place, &picture).unwrap();
            self.view.shown(frame);
            // Linux' console draws whole lines of 16.
            let rows = pixels.chunks(picture.stride as usize).take(picture.height as usize / 16 * 16);
            let drawn = rows.flat_map(|row| row[..picture.width as usize * 4].chunks(4));
            let mut drawn = drawn.map(|pixel| &pixel[..3]);
            let first = drawn.next().unwrap();
            colour = drawn.all(|pixel| pixel == first).then(|| first.try_into().unwrap());
        }
        self.link.send(self.view.outgoing()).map_err(|error| error.to_string())?;
        Ok(colour)
    }

    pub(super) fn sees(&mut self, colour: [u8; 3]) {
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

    pub(super) fn types(&mut self, key: u32) {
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
/// has no window. It keeps that and its log in `folder`. Returns the picture, a JPEG, if there is that program.
pub(super) fn has_a_preview(name: &str, reach: &Reach, folder: &Path) -> Option<Vec<u8>> {
    let Some(program) = built("guesthouse-viewer.exe") else {
        skipped("guesthouse-viewer isn't built, so there is no preview");
        return None;
    };
    let mut command = Command::new(program);
    let mut viewer =
        command.arg("--snapshot").env("LOCALAPPDATA", folder).stdin(Stdio::piped()).spawn().unwrap();
    let (given, _) = own_handoff(name, reach, viewer.id(), Gets::Nothing).unwrap();
    // With the pictures in memory it opens no graphics card. It would open the PC's own one otherwise, which may
    // draw the screen of whoever runs this.
    if !matches!(given.own_vmm, Some(OwnVmm::Open { .. })) {
        let _ = viewer.kill();
        panic!("the preview isn't given the memory with the pictures: {given:?}");
    }
    viewer.stdin.take().unwrap().write_all(&given.record()).unwrap();
    let started = Instant::now();
    let ended = loop {
        match viewer.try_wait().unwrap() {
            None if started.elapsed() < LIMIT => thread::sleep(Duration::from_millis(20)),
            ended => break ended,
        }
    };
    if ended.is_none() {
        let _ = viewer.kill();
    }
    let said = fs::read_to_string(folder.join(format!(r"Guesthouse\viewer-{name}-preview.log")));
    assert!(ended.is_some_and(|status| status.success()), "{ended:?}: {said:?}");
    assert!(said.as_ref().is_ok_and(|said| said.contains("snapshot on no card")), "{said:?}");
    let picture = fs::read(folder.join(format!(r"Guesthouse\previews\{name}.jpg"))).unwrap();
    assert!(picture.starts_with(&[0xff, 0xd8]), "{picture:?}");
    Some(picture)
}

/// What the VMM says of its own sandbox.
fn sandbox(reach: &Reach) -> String {
    let port = SerialPort::open(&reach.pipes.control, &[Server::Process(reach.process)]).unwrap();
    let (end, mut answer) = (Instant::now() + LIMIT, Vec::new());
    port.write_all_until(b"{\"op\":\"status\"}\n", end).unwrap();
    while !answer.ends_with(b"\n") {
        let mut piece = [0; 256];
        let read = port.read_until(&mut piece, end).unwrap();
        assert_ne!(read, 0, "{answer:?}");
        answer.extend_from_slice(&piece[..read]);
    }
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    answer["sandbox"].as_str().unwrap().to_owned()
}

/// The files of the machine in `folder` that some container is let at, and whether it may change them.
fn let_at(folder: &Path) -> Vec<(String, bool)> {
    let snapshots = fs::read_dir(folder.join("snapshots")).into_iter().flatten();
    let mut found: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .chain(snapshots)
        .filter_map(|file| {
            let file = file.unwrap();
            let list = Command::new("icacls").arg(file.path()).output().unwrap().stdout;
            let list = String::from_utf8_lossy(&list).into_owned();
            let line = list.lines().find(|line| line.contains("S-1-15-2-"))?;
            Some((file.file_name().into_string().unwrap(), line.contains('W')))
        })
        .collect();
    found.sort();
    found
}

/// Two ports that nothing on this PC has now.
pub(super) fn free_ports() -> [u16; 2] {
    let taken = [0, 0].map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());
    taken.map(|listener| listener.local_addr().unwrap().port())
}

/// A service whose machines run on the real VMM, with this guest.
fn on_the_own_vmm(test: &str, (vmm, kernel): (PathBuf, PathBuf)) -> (Setup, Arc<Running>) {
    let kernel = fs::read(kernel).unwrap();
    let files = std::env::temp_dir().join(format!("gh-requests-{test}-{}", std::process::id()));
    let start = Start::Kernel {
        kernel: files.join("kernel"),
        initrd: files.join("initrd"),
        append: guest::command_line(),
    };
    let sound_helper = built("guesthouse-kosm-helper.exe");
    let parts = Parts {
        vmm,
        sound_helper,
        camera_helper: None,
        tpm: files.join("none"),
        folders: files.join("none"),
        start: Some(start),
        switch: None,
    };
    let running = Arc::new(Running::with(parts));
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
        real_disks: true,
        ..Pretend::default()
    };
    let setup = setup(test, work);
    assert_eq!(setup.root, files);
    fs::write(files.join("kernel"), guest::with_a_screen(kernel)).unwrap();
    fs::write(files.join("initrd"), guest::files()).unwrap();
    for installed in ["kernel", "initrd"] {
        for_every_container(&files.join(installed));
    }
    (setup, running)
}

/// Makes the machine `name`, which is set up and has never run. Gives its disk, and the ports of this PC that lead
/// to its guest: SSH's and a forward's.
fn made(setup: &Setup, name: &str) -> (PathBuf, [u16; 2]) {
    let service = &setup.service;
    let machine = NewMachine { card: Card::None, ..new_machine(setup, name) };
    assert_eq!(ask(service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    let [ssh, web] = free_ports();
    let settings = MachineSettings {
        forwards: vec![Forward { host_port: web, guest_port: guest::PORT }],
        vmm_backend: VmmBackend::Native,
        ..hardware(2048, Card::None)
    };
    assert_eq!(ask(service, Request::Change { name: name.into(), settings }), [Answer::Ok]);
    service.machines().lock().get_mut(name).unwrap().settings.ssh_port = Some(ssh);
    // What a set-up machine has, in place of what the pretended setup made.
    let store = &service.machines().store;
    let disk = store.disk(name);
    fs::remove_file(&disk).unwrap();
    disk::create_vhdx(&disk, 1 << 30).unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
    (disk, [ssh, web])
}

/// What the guest answers: that it's there, and the address that its card has.
fn answer(disk: &Path) -> Vec<u8> {
    let card = Record::load(disk).unwrap().mac.unwrap();
    let card = card.split('-').map(|byte| u8::from_str_radix(byte, 16).unwrap());
    guest::ANSWER.bytes().chain(card).collect()
}

/// It doesn't mind being asked to shut down, so it's asked twice.
fn stop(service: &Arc<Service<Pretend>>, name: &str) {
    ask(service, Request::Stop { name: name.into() });
    super::wait_for(service, name, State::Stopping);
    ask(service, Request::Stop { name: name.into() });
    wait_for("it never stopped", || {
        let machines = service.machines().lock();
        (machines[name].state == State::Off && machines[name].idle()).then_some(())
    });
}

#[test]
fn a_machine_is_seen_and_typed_at_paused_stopped_and_started_again_on_the_own_vmm() {
    let Some(parts) = vmm_and_kernel() else { return };
    let name = &*own_name("screen");
    let (setup, running) = on_the_own_vmm("native-live", parts);
    let (service, files) = (&setup.service, &setup.root);
    let (disk, [ssh, web]) = made(&setup, name);
    let id = vm_id(name);
    let _ends = Ends(Arc::clone(&running), id.clone());

    // It starts blue. A forward and SSH's port lead to it, and its card has the machine's address.
    start_and_run(service, name);
    let first = running.reach(&id).unwrap();
    let mut viewer = Viewer::open(name, &first);
    viewer.sees(BLUE);
    // By then it has a guest. It's let at that one's files, and at nothing that says what it is to the service.
    assert_eq!(sandbox(&first), "applied");
    let folder = disk.parent().unwrap();
    let file = |name: &str| name.replace("DISK", disk.file_stem().unwrap().to_str().unwrap());
    let own = [(file("DISK.console.log"), true), (file("DISK.vhdx"), true)];
    assert_eq!(let_at(folder), own);
    wait_for("the guest never listened", || {
        log(service, name).contains(&Event::Guest(guest::LISTENS.into())).then_some(())
    });
    let answer = answer(&disk);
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
    has_a_preview(name, &first, files);
    let mut viewer = Viewer::open(name, &first);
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

    stop(service, name);
    assert!(running.reach(&id).is_none());
    wait_for("the window still waits for a VMM that has gone", || viewer.look().err());
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, web)).is_err(), "something still has its port");

    // On a snapshot of its disk it has the colour it was left with.
    snapshots::take(&disk, "red or green", 1, &RealDisks).unwrap();
    let [parent] = &snapshots::chain(&disk).unwrap()[..] else { panic!("one snapshot") };
    let kept = fs::read(parent).unwrap();
    start_and_run(service, name);
    let second = running.reach(&id).unwrap();
    assert!(second.process != first.process && second.pipes != first.pipes);
    let mut viewer = Viewer::open(name, &second);
    viewer.sees(GREEN);
    let mut with_a_snapshot = own.to_vec();
    with_a_snapshot.push((parent.file_name().unwrap().to_str().unwrap().to_owned(), false));
    with_a_snapshot.sort();
    assert_eq!(let_at(folder), with_a_snapshot);
    viewer.turns(TYPE_RED, RED);
    assert_eq!(hears(ssh, LIMIT).as_ref(), Some(&answer));
    stop(service, name);
    assert!(fs::read(parent).unwrap() == kept, "the snapshot was written to");

    let problems = network::problems(service, name);
    assert_eq!(problems, [""; 0]);
}
