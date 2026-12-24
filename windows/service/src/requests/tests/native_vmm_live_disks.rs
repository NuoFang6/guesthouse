//! A machine's disk on Guesthouse's own VMM through all that the service does with it: snapshots, growing, moving, a
//! VMM that is killed as the guest writes, and a drive that takes no more. A real Linux guest writes to the disk
//! and says itself what it finds there. It has a serial port and no screen, so this takes no graphics card.
//!
//! Each start of the guest has a list of its own of what it does. One guest runs at a time.

mod guest;

use super::native_vmm_live::needs::{for_every_container, skipped, vmm_and_kernel};
use super::native_vmm_live::{free_ports, own_name};
use super::network::{log, problems};
use super::*;
use guest::{Do, MIB, NOTHING, Piece, Said};
use guesthouse_hcs::disk;
use guesthouse_host_windows::native_vmm::{HeldShares, Start};
use guesthouse_host_windows::snapshots;
use guesthouse_host_windows::windows::native_vmm::{self, Parts, Running};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::sync::{LazyLock, MutexGuard};
use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, LockFile};

/// How long each step may take, which is far more than it does even on a busy PC.
const LIMIT: Duration = Duration::from_secs(180);
static NAME: LazyLock<String> = LazyLock::new(|| own_name("disks"));
const GIB: u64 = 1 << 30;
const SIZE_GB: u64 = 64;
/// How much of a new disk Windows gives a place in the file at a time. In one that is made on a snapshot it's 2 MiB.
const BLOCK: u64 = 32 * MIB;

const NEAR: Piece = Piece { at: MIB, len: MIB };
/// In two blocks, whichever size they have.
const ACROSS: Piece = Piece { at: BLOCK - MIB / 2, len: MIB };
/// A part of what the disk's own sectors have as one.
const SMALL: Piece = Piece { at: BLOCK + 8 * MIB + 3 * 4096, len: 4096 };
/// Two whole blocks of a disk that is made on a snapshot.
const BLOCKS: Piece = Piece { at: BLOCK + 16 * MIB, len: 4 * MIB };
const LAST: Piece = Piece { at: SIZE_GB * GIB - MIB, len: MIB };
const ALL: [Piece; 5] = [NEAR, ACROSS, SMALL, BLOCKS, LAST];

fn write(piece: Piece, name: &str) -> Do {
    Do::Write(piece, name.into())
}

struct Machine {
    service: Arc<Service<Pretend>>,
    running: Arc<Running>,
    /// What the guest starts from.
    initrd: PathBuf,
    /// These go in this order: the VMM, the files, and then it's the next one's turn.
    _ends: Ends,
    setup: Setup,
    _turn: MutexGuard<'static, ()>,
}

/// Ends the VMM when a test fails too.
struct Ends(Arc<Running>);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.end(&vm_id(&NAME));
    }
}

impl Machine {
    /// One that is set up, with an empty disk, or nothing if this PC can't run it.
    fn new(test: &str) -> Option<Self> {
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (vmm, kernel) = vmm_and_kernel()?;
        let test = format!("disks-{test}");
        let files = std::env::temp_dir().join(format!("gh-requests-{test}-{}", std::process::id()));
        let initrd = files.join("initrd");
        let start = Start::Kernel {
            kernel: files.join("kernel"),
            initrd: initrd.clone(),
            append: guest::COMMAND_LINE.into(),
        };
        let parts = Parts {
            vmm,
            sound_helper: None,
            camera_helper: None,
            tpm: files.join("none"),
            folders: files.join("none"),
            start: Some(start),
            switch: None,
        };
        let running = Arc::new(Running::with(parts));
        let ends = Ends(Arc::clone(&running));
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
        let setup = setup(&test, work);
        assert_eq!(setup.root, files);
        fs::copy(kernel, files.join("kernel")).unwrap();
        fs::write(&initrd, []).unwrap();
        for file in ["kernel", "initrd"] {
            for_every_container(&files.join(file));
        }

        let service = Arc::clone(&setup.service);
        let machine = NewMachine { card: Card::None, size_gb: SIZE_GB, ..new_machine(&setup, &NAME) };
        assert_eq!(ask(&service, Request::Create { machine }).last(), Some(&Answer::Done { reason: None }));
        let settings =
            MachineSettings { network: false, vmm_backend: VmmBackend::Native, ..hardware(2048, Card::None) };
        assert_eq!(ask(&service, Request::Change { name: NAME.clone(), settings }), [Answer::Ok]);
        // Not the one that every first machine gets: another service's test may run on this PC too.
        let [ssh, _] = free_ports();
        service.machines().lock().get_mut(NAME.as_str()).unwrap().settings.ssh_port = Some(ssh);
        // What a set-up machine has, in place of what the pretended setup made.
        let disk = service.machines().store.disk(&NAME);
        fs::remove_file(&disk).unwrap();
        disk::create_vhdx(&disk, SIZE_GB * GIB).unwrap();
        Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
        Some(Self { service, running, initrd, _ends: ends, setup, _turn: turn })
    }

    fn disk(&self) -> PathBuf {
        self.service.machines().store.disk(&NAME)
    }

    fn wait(&self, what: &str, is_so: impl Fn() -> bool) {
        let started = Instant::now();
        while !is_so() {
            assert!(started.elapsed() < LIMIT, "{what}: {:?}", log(&self.service, &NAME));
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_idle(&self) {
        self.wait("it never was done", || self.service.machines().lock()[NAME.as_str()].idle());
    }

    /// Asks for something that is done to the machine's disk while it's off, and waits until it is.
    fn asks(&self, request: Request) {
        const BEGUN: [&str; 4] = ["Taking the ", "Going back to ", "Deleting the ", "Moving its "];
        const DONE: [&str; 4] = ["Took the ", "Went back to ", "Deleted the ", "Moved its "];
        assert_eq!(ask(&self.service, request), [Answer::Ok]);
        // The machine is idle a moment before its log says how that ended.
        self.wait("it never said how that ended", || {
            let is_one = |text: &str, of: &[&str]| of.iter().any(|start| text.starts_with(start));
            let last = log(&self.service, &NAME).into_iter().rev().find_map(|event| match event {
                Event::Problem(_) => Some(true),
                Event::Note(text) if is_one(&text, &DONE) => Some(true),
                Event::Note(text) if is_one(&text, &BEGUN) => Some(false),
                _ => None,
            });
            last == Some(true)
        });
        self.wait_idle();
        assert_eq!(problems(&self.service, &NAME), [""; 0]);
    }

    fn snapshot(&self, label: &str) {
        self.asks(Request::Snapshot { name: NAME.clone(), label: label.into() });
    }

    fn id(&self, label: &str) -> u64 {
        let all = snapshots::list(&self.disk()).unwrap();
        all.iter().find(|snapshot| snapshot.label == label).unwrap().id
    }

    fn goes_back_to(&self, label: &str) {
        self.asks(Request::Revert { name: NAME.clone(), id: self.id(label) });
    }

    fn deletes(&self, label: &str) {
        self.asks(Request::DeleteSnapshot { name: NAME.clone(), id: self.id(label) });
    }

    fn moves_to(&self, folder: PathBuf) {
        self.asks(Request::Move { name: NAME.clone(), folder });
    }

    fn grow(&self, size_gb: u64) -> Vec<Answer> {
        ask(&self.service, Request::Grow { name: NAME.clone(), size_gb })
    }

    fn start(&self, list: &[Do]) {
        fs::write(&self.initrd, guest::files(list)).unwrap();
        assert_eq!(ask(&self.service, Request::Start { name: NAME.clone() }), [Answer::Ok]);
    }

    /// What the guest has said since it was started last, or as much of it as the service keeps.
    fn said(&self) -> Vec<Said> {
        let log = log(&self.service, &NAME);
        let start = log.iter().rposition(|event| *event == Event::State(State::Starting)).unwrap_or(0);
        let lines = log[start..].iter().filter_map(|event| match event {
            Event::Guest(line) => guest::said(line),
            _ => None,
        });
        lines.collect()
    }

    /// Starts the guest with this to do, and waits until it has turned the machine off.
    fn runs(&self, list: &[Do]) -> Vec<Said> {
        self.start(list);
        self.wait_idle();
        assert_eq!(problems(&self.service, &NAME), [""; 0]);
        let said = self.said();
        let numbers: Vec<usize> = said.iter().map(|said| said.number).collect();
        assert!(numbers.iter().copied().eq(0..list.len()), "{numbers:?}: {:?}", log(&self.service, &NAME));
        said
    }

    /// The guest changes this, and it's all on the disk.
    fn writes(&self, list: &[Do]) {
        let said = self.runs(list);
        assert!(said.iter().all(|said| said.went == "saved"), "{said:?}");
    }

    /// The guest finds these names in these places, each as whole as it was written.
    fn finds(&self, wanted: &[(Piece, &str)]) {
        let list: Vec<Do> = wanted.iter().map(|(piece, _)| Do::Read(*piece)).collect();
        let found = self.runs(&list);
        let found: Vec<_> = found.iter().map(|said| (said.name.as_str(), said.went.as_str())).collect();
        let wanted: Vec<_> = wanted.iter().map(|(_, name)| (*name, "whole")).collect();
        assert_eq!(found, wanted);
    }
}

fn all(name: &str) -> [(Piece, &str); ALL.len()] {
    ALL.map(|piece| (piece, name))
}

fn write_all(name: &str) -> [Do; ALL.len()] {
    ALL.map(|piece| write(piece, name))
}

#[test]
fn a_guest_finds_what_it_had_when_it_goes_back_to_a_snapshot() {
    let Some(machine) = Machine::new("back") else { return };
    machine.finds(&all(NOTHING));
    machine.writes(&write_all("first"));
    machine.snapshot("one");
    machine.finds(&all("first"));
    let changes = [write(NEAR, "second"), write(ACROSS, "second"), write(SMALL, "second"), Do::Empty(BLOCKS)];
    machine.writes(&changes);
    let second =
        [(NEAR, "second"), (ACROSS, "second"), (SMALL, "second"), (BLOCKS, NOTHING), (LAST, "first")];
    machine.finds(&second);
    machine.goes_back_to("one");
    machine.finds(&all("first"));
    // A second time, as the first mustn't have used it up.
    machine.writes(&write_all("third"));
    machine.goes_back_to("one");
    machine.finds(&all("first"));
}

#[test]
fn a_chain_of_three_reads_the_same_without_the_one_in_the_middle() {
    let Some(machine) = Machine::new("chain") else { return };
    machine.writes(&write_all("first"));
    machine.snapshot("one");
    machine.writes(&[write(NEAR, "second"), write(ACROSS, "second"), Do::Empty(BLOCKS)]);
    machine.snapshot("two");
    machine.writes(&[write(ACROSS, "third"), write(SMALL, "third")]);
    machine.snapshot("three");
    machine.writes(&[write(LAST, "fourth")]);
    let last = [(NEAR, "second"), (ACROSS, "third"), (SMALL, "third"), (BLOCKS, NOTHING), (LAST, "fourth")];

    // The third is made on it, so its disk stays as long as that one is there.
    machine.deletes("two");
    assert_eq!(snapshots::chain(&machine.disk()).unwrap().len(), 3);
    machine.finds(&last);
    // Then Windows merges the machine's disk into both, with all that the guest emptied.
    machine.deletes("three");
    assert_eq!(snapshots::chain(&machine.disk()).unwrap().len(), 1);
    machine.finds(&last);
    machine.goes_back_to("one");
    machine.finds(&all("first"));
    // Into the first disk of all.
    machine.writes(&[write(SMALL, "fifth"), Do::Empty(BLOCKS)]);
    machine.deletes("one");
    assert!(snapshots::chain(&machine.disk()).unwrap().is_empty());
    machine.finds(&[
        (NEAR, "first"),
        (ACROSS, "first"),
        (SMALL, "fifth"),
        (BLOCKS, NOTHING),
        (LAST, "first"),
    ]);
}

#[test]
fn branches_of_snapshots_have_nothing_of_each_other() {
    let Some(machine) = Machine::new("branches") else { return };
    machine.writes(&write_all("first"));
    machine.snapshot("base");
    machine.writes(&[write(NEAR, "left"), write(BLOCKS, "left")]);
    machine.snapshot("left");
    machine.goes_back_to("base");
    machine.writes(&[write(NEAR, "right"), write(SMALL, "right"), Do::Empty(ACROSS)]);
    machine.snapshot("right");
    let right = [(NEAR, "right"), (ACROSS, NOTHING), (SMALL, "right"), (BLOCKS, "first"), (LAST, "first")];

    machine.goes_back_to("left");
    let left = [(NEAR, "left"), (ACROSS, "first"), (SMALL, "first"), (BLOCKS, "left"), (LAST, "first")];
    machine.finds(&left);
    machine.writes(&[write(LAST, "gone")]);
    machine.goes_back_to("right");
    machine.finds(&right);
    machine.deletes("left");
    machine.finds(&right);
    machine.deletes("base");
    machine.deletes("right");
    assert!(snapshots::chain(&machine.disk()).unwrap().is_empty());
    machine.finds(&right);
}

#[test]
fn a_guest_sees_that_its_disk_has_grown() {
    const GROWN_GB: u64 = 96;
    let end_of = |size_gb: u64| Piece { at: size_gb * GIB - MIB, len: MIB };
    let behind = |size_gb: u64| Do::Read(Piece { at: size_gb * GIB, len: MIB });
    let Some(machine) = Machine::new("grown") else { return };
    let went =
        |list: &[Do]| -> Vec<String> { machine.runs(list).into_iter().map(|said| said.went).collect() };
    machine.writes(&write_all("first"));
    machine.snapshot("one");
    machine.writes(&[write(NEAR, "second")]);
    // The disk is made on another, so it doesn't yet.
    assert!(matches!(machine.grow(GROWN_GB).as_slice(), [Answer::Refused { .. }]));
    assert_eq!(went(&[Do::Read(LAST), behind(SIZE_GB)]), ["whole", "unread"]);

    machine.deletes("one");
    assert_eq!(machine.grow(GROWN_GB), [Answer::Ok]);
    let now = [behind(SIZE_GB), Do::Read(end_of(GROWN_GB)), behind(GROWN_GB)];
    assert_eq!(went(&now), ["whole", "whole", "unread"]);
    let over_the_old_end = Piece { at: SIZE_GB * GIB - 4096, len: MIB };
    machine.writes(&[write(over_the_old_end, "grown"), write(end_of(GROWN_GB), "grown")]);
    let mut wanted = vec![(over_the_old_end, "grown"), (end_of(GROWN_GB), "grown"), (NEAR, "second")];
    wanted.extend([ACROSS, SMALL, BLOCKS].map(|piece| (piece, "first")));
    machine.finds(&wanted);
    // A snapshot of it is as large.
    machine.snapshot("two");
    machine.writes(&[write(end_of(GROWN_GB), "more")]);
    machine.goes_back_to("two");
    machine.finds(&wanted);
}

#[test]
fn a_machine_with_snapshots_runs_from_another_folder_and_back_in_its_own() {
    let Some(machine) = Machine::new("moved") else { return };
    machine.writes(&write_all("first"));
    machine.snapshot("one");
    machine.writes(&[write(NEAR, "second"), Do::Empty(BLOCKS)]);
    machine.snapshot("two");
    machine.writes(&[write(ACROSS, "third")]);
    let third = [(NEAR, "second"), (ACROSS, "third"), (SMALL, "first"), (BLOCKS, NOTHING), (LAST, "first")];

    let old = machine.disk();
    let elsewhere = machine.setup.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    machine.moves_to(elsewhere.clone());
    // Nothing of it is left where it was, so nothing can be read from there.
    assert_eq!(machine.disk(), elsewhere.join(NAME.as_str()).join(old.file_name().unwrap()));
    assert!(!old.exists() && !old.with_file_name("snapshots").exists());
    machine.finds(&third);
    machine.writes(&[write(LAST, "fourth")]);
    machine.goes_back_to("one");
    machine.finds(&all("first"));
    machine.writes(&[write(SMALL, "fifth")]);

    machine.moves_to(PathBuf::new());
    assert_eq!(machine.disk(), old);
    machine.finds(&[
        (NEAR, "first"),
        (ACROSS, "first"),
        (SMALL, "fifth"),
        (BLOCKS, "first"),
        (LAST, "first"),
    ]);
    machine.goes_back_to("two");
    machine.finds(&[
        (NEAR, "second"),
        (ACROSS, "first"),
        (SMALL, "first"),
        (BLOCKS, NOTHING),
        (LAST, "first"),
    ]);
}

/// How many numbers a run has. What is read back is twice this, and the service keeps 500 events.
const MOST: usize = 200;

/// What is found at each number's place, by the side of its block: the name, and how it went.
type Found = BTreeMap<(u64, usize), (String, String)>;

/// What the guest was writing when the VMM was killed.
struct Killed {
    run: char,
    side: u64,
    /// The last that the guest said was saved. It may have come further than that.
    newest: usize,
}

/// Each number has a block of its own, of those that a disk made on a snapshot has, so there each one changes the
/// disk's table. It fills one side of the block. What an earlier run wrote on the other has to stay.
fn place(side: u64, number: usize) -> Piece {
    Piece { at: number as u64 * 2 * MIB + side * MIB, len: MIB }
}

fn numbered(run: char, number: usize) -> String {
    format!("{run}{number:06}")
}

/// Has the guest write one number after the other, and kills the VMM in the middle of that.
fn killed_as_it_writes(machine: &Machine, run: char, side: u64) -> Killed {
    const ENOUGH: usize = 20;
    // Read here, as the service looks at it only now and then, and the guest would be done by then.
    let console = machine.disk().with_extension("console.log");
    let said = || -> Vec<Said> {
        let text = fs::read(&console).unwrap_or_default();
        String::from_utf8_lossy(&text).lines().filter_map(guest::said).collect()
    };
    // What the guest said the last time.
    let _ = fs::remove_file(&console);
    assert!(said().is_empty());
    let list: Vec<Do> = (0..MOST).map(|number| write(place(side, number), &numbered(run, number))).collect();
    machine.start(&list);
    let started = Instant::now();
    while said().len() < ENOUGH {
        assert!(started.elapsed() < LIMIT, "it never wrote enough: {:?}", log(&machine.service, &NAME));
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(machine.running.end(&vm_id(&NAME)), Some(Ok(())));
    machine.wait_idle();
    assert_eq!(problems(&machine.service, &NAME), [""; 0]);
    let said = said();
    assert!(said.iter().enumerate().all(|(at, said)| said.number == at && said.went == "saved"), "{said:?}");
    assert!(said.len() < MOST, "it was done before it was killed");
    assert!(names_a_log(&machine.disk()), "the disk was closed, so this shows nothing of a killed VMM");
    Killed { run, side, newest: said.len() - 1 }
}

/// Whether the disk's file names a log that has to be gone through first, which a disk that was closed doesn't. Of
/// its two headers the one with the higher number counts.
fn names_a_log(disk: &Path) -> bool {
    let mut file = File::open(disk).unwrap();
    let headers = [64 << 10, 128 << 10].map(|at| {
        let mut header = [0; 64];
        file.seek(SeekFrom::Start(at)).unwrap();
        file.read_exact(&mut header).unwrap();
        assert_eq!(&header[..4], b"head");
        header
    });
    let number = |header: &[u8; 64]| u64::from_le_bytes(header[8..16].try_into().unwrap());
    let newest = headers.iter().max_by_key(|header| number(header)).unwrap();
    newest[48..].iter().any(|byte| *byte != 0)
}

/// What is on both sides of each block, as a guest can have come further than it had time to tell.
fn finds_everywhere(machine: &Machine) -> Found {
    let places: Vec<_> = (0..2).flat_map(|side| (0..MOST).map(move |number| (side, number))).collect();
    let list: Vec<Do> = places.iter().map(|(side, number)| Do::Read(place(*side, *number))).collect();
    let found = machine.runs(&list).into_iter().map(|said| (said.name, said.went));
    places.into_iter().zip(found).collect()
}

/// All that was saved is there. The guest writes one after the other, so behind the newest that it told of come the
/// ones that it had no time to tell of, then at most one that it was at, and then what was there before.
fn has_all_that_was_saved(machine: &Machine, before: &Found, killed: &Killed) -> Found {
    let &Killed { run, side, newest } = killed;
    let found = finds_everywhere(machine);
    let mut was_at_it = false;
    for (at, now) in &found {
        let number = at.1;
        let new = (numbered(run, number), "whole".to_owned());
        let old = before.get(at).cloned().unwrap_or((NOTHING.into(), "whole".into()));
        if at.0 != side || was_at_it {
            assert_eq!(*now, old, "{at:?} isn't what it was, and {newest} was the newest");
        } else if *now != new {
            assert!(number > newest, "{at:?} was saved, and now it's {now:?}");
            assert!(*now == old || now.1 == "broken", "{at:?} is {now:?}");
            was_at_it = true;
        }
    }
    found
}

/// Two of the snapshots are taken of the disk just as the VMM left it, with a log, before anything else has it open.
/// Whether the VMM is killed between the log and the table is luck here. The tests of the disk's own code cut it off
/// at each write.
#[test]
fn a_vmm_killed_as_the_guest_writes_loses_nothing_that_was_saved() {
    let Some(machine) = Machine::new("killed") else { return };
    let killed = killed_as_it_writes(&machine, 'a', 0);
    machine.snapshot("one");
    let first = has_all_that_was_saved(&machine, &Found::new(), &killed);
    // On the snapshot, and opened again by the VMM itself.
    let killed = killed_as_it_writes(&machine, 'b', 1);
    let second = has_all_that_was_saved(&machine, &first, &killed);
    // The next has only new blocks again.
    machine.snapshot("two");
    let killed = killed_as_it_writes(&machine, 'c', 0);
    machine.snapshot("three");
    let third = has_all_that_was_saved(&machine, &second, &killed);

    let still_has = |wanted: &Found| assert_eq!(finds_everywhere(&machine), *wanted);
    machine.goes_back_to("one");
    still_has(&first);
    machine.goes_back_to("three");
    still_has(&third);
    for label in ["one", "two", "three"] {
        machine.deletes(label);
    }
    assert!(snapshots::chain(&machine.disk()).unwrap().is_empty());
    // Now that Windows has merged them.
    still_has(&third);
}

/// Blocks of the disk that nobody has written to yet.
fn new_blocks() -> impl Iterator<Item = Piece> {
    (4..20).map(|number| Piece { at: number * BLOCK, len: MIB })
}

/// The guest writes to one new block after the other, until the drive takes no more. What it was refused changes
/// nothing, and what has a place goes on. `room` gives the drive room again.
fn fills_the_drive(machine: &Machine, room: impl FnOnce()) {
    let mut list: Vec<Do> = new_blocks().map(|piece| write(piece, "filled")).collect();
    // Two with a place of their own, the second time over.
    list.extend([write(NEAR, "after"), write(BLOCKS, "after")]);
    let went = machine.runs(&list);
    let (new, old) = went.split_at(list.len() - 2);
    let taken = new.iter().take_while(|said| said.went == "saved").count();
    assert!(taken > 0 && taken < new.len(), "{went:?}");
    assert!(new[taken..].iter().all(|said| said.went == "refused"), "{went:?}");
    assert!(old.iter().all(|said| said.went == "saved"), "{went:?}");

    let mut wanted: Vec<_> = new_blocks()
        .enumerate()
        .map(|(number, piece)| (piece, if number < taken { "filled" } else { NOTHING }))
        .collect();
    wanted.extend([(NEAR, "after"), (BLOCKS, "after"), (ACROSS, "first"), (SMALL, "first"), (LAST, "first")]);
    machine.finds(&wanted);
    room();
    let refused: Vec<Piece> = new_blocks().skip(taken).collect();
    machine.writes(&refused.iter().map(|piece| write(*piece, "at last")).collect::<Vec<_>>());
    for (_, name) in wanted.iter_mut().filter(|(piece, _)| refused.contains(piece)) {
        *name = "at last";
    }
    machine.finds(&wanted);
}

/// No drive of this PC's is filled for it. Windows refuses each write to a part of a file that somebody else has
/// locked, so the disk's file is locked from a little behind its end on. A drive that is full refuses the file its
/// new length already, which the next test has.
#[test]
fn a_file_that_takes_no_more_costs_the_guest_only_what_it_was_refused() {
    let Some(machine) = Machine::new("locked") else { return };
    machine.writes(&write_all("first"));
    let disk = machine.disk();
    let file = File::options().read(true).share_mode(7).open(&disk).unwrap();
    let from = file.metadata().unwrap().len() + 3 * BLOCK;
    let length = i64::MAX as u64 - from;
    // SAFETY: the file is open.
    let locked = unsafe {
        LockFile(file.as_raw_handle(), from as u32, (from >> 32) as u32, length as u32, (length >> 32) as u32)
    };
    assert_ne!(locked, 0, "{}", io::Error::last_os_error());
    fills_the_drive(&machine, || drop(file));
}

/// Its folder goes with it, and nothing else on the drive.
struct OnTheDrive(PathBuf);

impl Drop for OnTheDrive {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `GUESTHOUSE_TEST_SMALL_DRIVE` names a folder on a drive with NTFS that is smaller than 1 GiB and has between 200
/// and 400 MiB free, such as a small virtual disk, which only an administrator can make. Without it the test is
/// skipped.
#[test]
fn a_full_drive_costs_the_guest_only_what_it_was_refused() {
    let Some(drive) = std::env::var_os("GUESTHOUSE_TEST_SMALL_DRIVE").map(PathBuf::from) else {
        skipped("GUESTHOUSE_TEST_SMALL_DRIVE doesn't name a folder on a small drive");
        return;
    };
    let path: Vec<u16> = drive.as_os_str().encode_wide().chain([0]).collect();
    let [mut free, mut size] = [0; 2];
    // SAFETY: the path ends in a zero, and both numbers that are asked for have a place to go.
    let known = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut size, std::ptr::null_mut()) };
    assert_ne!(known, 0, "{}: {}", drive.display(), io::Error::last_os_error());
    // So that nobody's own drive is ever filled, not even one that is nearly full.
    let is_small = size < GIB && (200 * MIB..400 * MIB).contains(&free);
    assert!(is_small, "{} has {size} bytes, and {free} of them are free", drive.display());
    let there = drive.join(NAME.as_str());
    assert!(!there.exists(), "{} isn't this test's", there.display());
    // Goes last, when nothing has a file there open any more.
    let _goes = OnTheDrive(there.clone());
    let Some(machine) = Machine::new("full") else { return };
    machine.writes(&write_all("first"));
    machine.moves_to(drive);
    // The larger drive that it was on has room.
    fills_the_drive(&machine, || machine.moves_to(PathBuf::new()));
    assert!(!there.exists());
}
