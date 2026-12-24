//! Pause and Continue as the app and other programs ask for them, with a real Linux guest on the real VMM. It draws
//! nothing: the machine has no card, its guest no screen, and nobody looks. Nothing leaves this PC.

use super::native_vmm_live::build::{DATA_AT, calls, initrd, program};
use super::native_vmm_live::guest::{forever, jump};
use super::native_vmm_live::needs::{for_every_container, vmm_and_kernel};
use super::native_vmm_live::own_name;
use super::network::{log, problems, start_and_run};
use super::*;
use guesthouse_control::Forward;
use guesthouse_host_windows::native_vmm::Start;
use guesthouse_host_windows::record::Record;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Running};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: Duration = Duration::from_secs(120);
const LISTENS: &str = "guesthouse: the guest listens";
/// Each connection to the first port gets one record. One connection to the second gets one for each byte.
const PORTS: [u16; 2] = [22, 23];
/// A record: this, the guest's wall clock, and its time since the start.
const MARK: &[u8; 16] = b"guesthouse-pause";
const RECORD: usize = 48;
/// Where the records of each port are on the disk.
const KEPT_AT: [u64; 2] = [0, 4096];

/// The files of a guest that reads its clocks, has its disk take what they say, and only then says it on the network.
fn files() -> Vec<u8> {
    let [read, write, open, pwrite, ioctl] = [0, 1, 2, 18, 16];
    let [socket, accept, bind, listen, fork] = [41, 43, 49, 50, 57];
    let [close, sync, mount, clock] = [3, 74, 165, 228];
    let [disk, first, second, visitor] = [3, 4, 5, 6];
    let [set_flags, set_address, set_mask] = [0x8914, 0x8916, 0x891c];

    let mut data = Vec::new();
    let mut keep = |bytes: &[u8]| {
        data.resize(data.len().next_multiple_of(8), 0);
        let at = DATA_AT + data.len() as u64;
        data.extend(bytes);
        at
    };
    let [devices, folder, name] = [&b"devtmpfs\0"[..], b"/dev\0", b"/dev/vda\0"].map(&mut keep);
    let address = |port: u16, address: [u8; 4]| {
        let mut raw = [0; 16];
        raw[0] = 2;
        raw[2..4].copy_from_slice(&port.to_be_bytes());
        raw[4..8].copy_from_slice(&address);
        raw
    };
    let card = |rest: [u8; 16]| [&b"eth0\0\0\0\0\0\0\0\0\0\0\0\0"[..], &rest, &[0; 8]].concat();
    let own = keep(&card(address(0, [10, 0, 2, 15])));
    let mask = keep(&card(address(0, [255, 255, 255, 0])));
    let up = keep(&card([0x41, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    let anyone = PORTS.map(|port| keep(&address(port, [0; 4])));
    let listens = keep(format!("{LISTENS}\n").as_bytes());
    let record = keep(&[&MARK[..], &[0; RECORD - 16]].concat());

    let says = |at: u64| {
        calls(&[
            (clock, &[0, record + 16]),
            (clock, &[1, record + 32]),
            (pwrite, &[disk, record, RECORD as u64, at]),
            (sync, &[disk]),
            (write, &[visitor, record, RECORD as u64]),
        ])
    };
    let start = calls(&[
        (mount, &[devices, folder, devices, 0, 0]),
        (open, &[name, 2]),
        (socket, &[2, 1, 0]),
        (socket, &[2, 1, 0]),
        (ioctl, &[first, set_address, own]),
        (ioctl, &[first, set_mask, mask]),
        (ioctl, &[first, set_flags, up]),
        (bind, &[first, anyone[0], 16]),
        (bind, &[second, anyone[1], 16]),
        (listen, &[first, 4]),
        (listen, &[second, 4]),
        (write, &[1, listens, LISTENS.len() as u64 + 1]),
        (fork, &[]),
    ]);
    let visits = [calls(&[(accept, &[first, 0, 0])]), says(KEPT_AT[0]), calls(&[(close, &[visitor])])];
    let visits = forever(visits.concat());
    let asked = forever([calls(&[(read, &[visitor, listens, 1])]), says(KEPT_AT[1])].concat());
    // The one that has a child goes on behind what the child does.
    let is_parent = [vec![0x85, 0xc0], jump(&[0x0f, 0x85], visits.len() as i64)].concat();
    let stays = [calls(&[(accept, &[second, 0, 0])]), asked].concat();
    initrd(program(&[start, is_parent, visits, stays].concat(), &data))
}

/// What the guest's clocks said, in seconds: the one on its wall, and the time since its start.
#[derive(Debug, Clone, Copy)]
struct Clocks {
    wall: f64,
    start: f64,
}

impl Clocks {
    fn of(record: &[u8]) -> Self {
        assert_eq!(&record[..16], MARK);
        let number = |at: usize| u64::from_le_bytes(record[at..at + 8].try_into().unwrap()) as f64;
        let seconds = |at| number(at) + number(at + 8) / 1e9;
        Self { wall: seconds(16), start: seconds(32) }
    }

    /// How far the guest's wall clock is behind this PC's.
    fn behind(self) -> f64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() - self.wall
    }
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    // A pause may come before the answer.
    stream.set_read_timeout(Some(2 * LIMIT)).unwrap();
    stream
}

fn next(stream: &mut TcpStream) -> std::io::Result<[u8; RECORD]> {
    let mut record = [0; RECORD];
    stream.read_exact(&mut record).map(|()| record)
}

fn visit(port: u16) -> Clocks {
    Clocks::of(&next(&mut connect(port)).unwrap())
}

/// Ends the machine when the test fails too.
struct Ends(Arc<Running>, String);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.end(&self.1);
    }
}

#[test]
fn a_guest_goes_on_where_it_was_with_its_network_its_disk_and_its_time() {
    goes_on("pause-live", [1, 8]);
}

/// Longer than the guest's network waits for an answer of its.
#[test]
#[ignore = "it takes four minutes"]
fn a_guest_goes_on_after_minutes_too() {
    goes_on("pause-long-live", [60, 150]);
}

fn goes_on(called: &str, seconds: [u64; 2]) {
    let Some((vmm, kernel)) = vmm_and_kernel() else { return };
    let files_at = std::env::temp_dir().join(format!("gh-requests-{called}-{}", std::process::id()));
    let start = Start::Kernel {
        kernel: files_at.join("kernel"),
        initrd: files_at.join("initrd"),
        append: "console=ttyS0 panic=-1 quiet".into(),
    };
    let parts = Parts {
        vmm,
        sound_helper: None,
        camera_helper: None,
        tpm: files_at.join("none"),
        folders: files_at.join("none"),
        switch: None,
        start: Some(start),
    };
    let running = Arc::new(Running::with(parts));
    let name = &own_name(called);
    let id = vm_id(name);
    let ends = Ends(Arc::clone(&running), id.clone());
    let boots: Box<Boots> = {
        let running = Arc::clone(&running);
        Box::new(move |settings, sink, stop, ctl| {
            let settings = BootSettings { jail: false, ..settings.clone() };
            native_vmm::boot(&settings, &HeldShares::default(), sink, stop, ctl, &running)
        })
    };
    let pauses: Box<Pauses> = {
        let running = Arc::clone(&running);
        Box::new(move |id, on, sink| running.pause(id, on, sink))
    };
    let work = Pretend {
        native_vmm: NativeVmm { available: true, reason: None },
        linux_installer: Some(files_at.join("image.iso")),
        boots: Some(boots),
        pauses: Some(pauses),
        ..Pretend::default()
    };
    let setup = setup(called, work);
    assert_eq!(setup.root, files_at);
    fs::copy(kernel, files_at.join("kernel")).unwrap();
    fs::write(files_at.join("initrd"), files()).unwrap();
    for installed in ["kernel", "initrd"] {
        for_every_container(&files_at.join(installed));
    }

    let service = &setup.service;
    let machine = NewMachine { card: Card::None, ..new_machine(&setup, name) };
    assert_eq!(ask(service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
    let free = PORTS.map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
    let ports = free.map(|listener| listener.local_addr().unwrap().port());
    let settings = MachineSettings {
        forwards: vec![Forward { host_port: ports[1], guest_port: PORTS[1] }],
        vmm_backend: VmmBackend::Native,
        ..hardware(2048, Card::None)
    };
    assert_eq!(ask(service, Request::Change { name: name.clone(), settings }), [Answer::Ok]);
    // The first is SSH's, which leads there anyway. The port that the service chose for it may be another program's.
    service.machines().lock().get_mut(name.as_str()).unwrap().settings.ssh_port = Some(ports[0]);
    // What a set-up machine has, in place of what the pretended setup made.
    let disk = service.machines().store.disk(name);
    fs::remove_file(&disk).unwrap();
    guesthouse_hcs::disk::create_vhdx(&disk, 1 << 30).unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();

    let begin = || {
        let heard =
            || log(service, name).iter().filter(|said| **said == Event::Guest(LISTENS.into())).count();
        let before = heard();
        start_and_run(service, name);
        let waited = Instant::now();
        while heard() == before {
            assert!(waited.elapsed() < LIMIT, "{:?}", log(service, name));
            thread::sleep(Duration::from_millis(20));
        }
    };
    let pause = || {
        assert_eq!(ask(service, Request::Pause { name: name.clone() }), [Answer::Ok]);
        assert_eq!(status(service)[0].state, State::Paused);
    };
    begin();
    let mut open = connect(ports[1]);
    let mut asks = || {
        open.write_all(b"?").unwrap();
        Clocks::of(&next(&mut open).unwrap())
    };
    let first = asks();
    println!("before: {first:?}, {:.3} s behind", first.behind());

    // It's visited all the while, so each pause comes in the middle of its work.
    let over = AtomicBool::new(false);
    let last = thread::scope(|scope| {
        let visits = scope.spawn(|| {
            let mut count = 0;
            while !over.load(Ordering::SeqCst) {
                visit(ports[0]);
                count += 1;
            }
            count
        });
        // Told to end when one of these fails too.
        struct Over<'a>(&'a AtomicBool);
        impl Drop for Over<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _over = Over(&over);
        let mut before = asks();
        for length in seconds.map(Duration::from_secs) {
            let took = Instant::now();
            pause();
            println!("paused after {:?}", took.elapsed());
            let held = Instant::now();
            thread::sleep(length);
            assert_eq!(ask(service, Request::Continue { name: name.clone() }), [Answer::Ok]);
            let held = held.elapsed().as_secs_f64();
            let went_on = Instant::now();
            assert_eq!(status(service)[0].state, State::Running);
            let after = asks();
            let answered = went_on.elapsed();
            println!(
                "held for {held:.3} s, answered {answered:?} later: {after:?}, {:.3} s behind",
                after.behind()
            );
            assert!(answered < Duration::from_secs(5), "{answered:?}");
            // It didn't notice: its own time stood still.
            let passed = after.start - before.start;
            assert!(passed < took.elapsed().as_secs_f64() - held + 0.25, "{passed} s of {held}");
            // Its wall clock did too, until the VMM told it the time.
            let mut now = after;
            while now.behind().abs() > 1.0 {
                assert!(went_on.elapsed() < Duration::from_secs(15), "{:.3} s behind", now.behind());
                thread::sleep(Duration::from_millis(20));
                now = asks();
            }
            println!("its clock is right {:?} later, {:.3} s behind", went_on.elapsed(), now.behind());
            before = asks();
        }
        // Paused, it hears nothing, and answers what it was asked once it goes on.
        pause();
        let mut late = connect(ports[0]);
        late.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let error = next(&mut late).unwrap_err();
        assert!(matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock), "{error}");
        late.set_read_timeout(Some(LIMIT)).unwrap();
        assert_eq!(ask(service, Request::Continue { name: name.clone() }), [Answer::Ok]);
        Clocks::of(&next(&mut late).unwrap());
        over.store(true, Ordering::SeqCst);
        println!("{} visits", visits.join().unwrap());

        // Asked to shut down, a paused one goes on, and then turns itself off. It has nobody who hears its power
        // button, so it's also asked by force, which its kernel hears.
        let last = asks();
        pause();
        ask(service, Request::Stop { name: name.clone() });
        running.hurry(&id);
        last
    });
    let is_off_within = |limit| {
        let waited = Instant::now();
        while !service.machines().lock()[name.as_str()].idle() {
            assert!(waited.elapsed() < limit, "{:?}", log(service, name));
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(status(service)[0].state, State::Off);
        waited.elapsed()
    };
    println!("off {:?} after it was asked to", is_off_within(Duration::from_secs(20)));
    // What it said last is on its disk.
    let kept = fs::read(&disk).unwrap();
    let mut records = kept.windows(16).enumerate().filter(|(_, bytes)| bytes == MARK).map(|(at, _)| at);
    assert!(records.any(|at| Clocks::of(&kept[at..at + RECORD]).start == last.start), "{last:?}");

    // It starts again, and one that is paused can be stopped at once too.
    begin();
    visit(ports[0]);
    pause();
    running.end(&id).unwrap().unwrap();
    is_off_within(LIMIT);
    assert_eq!(problems(service, name), [""; 0]);
    drop(ends);
}
