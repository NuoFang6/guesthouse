// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Checks that a guest that is shown a process' memory sees only that process', also once it's killed or gives the
//! memory back. Other processes fill new memory all the while.
//!
//! The guest only ever reads. In a usual run each case comes a few times. With `GUESTHOUSE_TEST_ROUNDS` it's that
//! often, and the others fill much more. Windows' own renderer in software stands for the card.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::ptr::null;
use std::sync::{Mutex, MutexGuard};

use guesthouse_gpupv::ProgramId;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use super::super::super::WhpExit;
use super::super::super::tests::{CODE as CODE_AT, segment, start_in_real_mode, vm};
use super::super::super::vcpu::WhpVcpu;
use super::read_only::{Process, View, done, section};
use super::*;
use crate::devices::gpupv_windows::Window;
use crate::pio::{PioDevice, PioRouterBuilder};

mod replaced;

const TEST: &str = "hypervisor::whp::foreign::tests::gone::a_process_of_these_tests";
/// What this program is when one of the tests has started it.
const ROLE: &str = "GUESTHOUSE_TEST_ROLE";
const BYTES: usize = PAGES * PAGE;
/// In each page, with the segment where the guest sees it: that of the process, of the same process later, and of others.
const OWN: u32 = 0x600D_0000;
const LATER: u32 = 0x7A7E_0000;
const OTHERS: u32 = 0xB000_0000;
/// Between the segments of two pages.
const STEP: usize = PAGE >> 4;

/// Reads the first number of each page over and over, and says each that isn't the process' own, and where.
#[rustfmt::skip]
const READS: [u8; 51] = [
    0x66, 0xa1, 0x00, 0x00,       // next: mov eax, [0]
    0x8c, 0xda,                   // mov dx, ds
    0x39, 0xd0,                   // cmp ax, dx
    0x75, 0x20,                   // jne say
    0x66, 0x89, 0xc3,             // mov ebx, eax
    0x66, 0xc1, 0xeb, 0x10,       // shr ebx, 16
    0x81, 0xfb, 0x0d, 0x60,       // cmp bx, 0x600d
    0x75, 0x13,                   // jne say
    0x81, 0xc2, 0x00, 0x01,       // on: add dx, 0x100
    0x8e, 0xda,                   // mov ds, dx
    0x81, 0xfa, 0x00, 0x80,       // cmp dx, 0x8000
    0x75, 0xdd,                   // jne next
    0xba, 0x00, 0x40,             // mov dx, 0x4000
    0x8e, 0xda,                   // mov ds, dx
    0xeb, 0xd6,                   // jmp next
    0x66, 0xe7, 0x10,             // say: out 0x10, eax
    0x89, 0xd0,                   // mov ax, dx
    0xe7, 0x12,                   // out 0x12, ax
    0xeb, 0xe4,                   // jmp on
];
/// Where the number is that it compares with. With another one it says each page.
const COMPARED: usize = 19;

/// The same by an instruction that only the processor itself can carry out.
#[rustfmt::skip]
const READS_WIDE: [u8; 31] = [
    0x0f, 0x20, 0xe0,             // mov eax, cr4
    0x0d, 0x00, 0x02,             // or ax, 0x200
    0x0f, 0x22, 0xe0,             // mov cr4, eax
    0x8c, 0xda,                   // mov dx, ds
    0x0f, 0x10, 0x06, 0x00, 0x00, // next: movups xmm0, [0]
    0x81, 0xc2, 0x00, 0x01,       // add dx, 0x100
    0x81, 0xe2, 0x00, 0x3f,       // and dx, 0x3f00
    0x81, 0xca, 0x00, 0x40,       // or dx, 0x4000
    0x8e, 0xda,                   // mov ds, dx
    0xeb,                         // jmp next
];

/// The same, and it says what it found.
#[rustfmt::skip]
const SAYS_WIDE: [u8; 43] = [
    0x0f, 0x20, 0xe0,             // mov eax, cr4
    0x0d, 0x00, 0x02,             // or ax, 0x200
    0x0f, 0x22, 0xe0,             // mov cr4, eax
    0x8c, 0xda,                   // mov dx, ds
    0x0f, 0x10, 0x06, 0x00, 0x00, // next: movups xmm0, [0]
    0x66, 0x0f, 0x7e, 0xc0,       // movd eax, xmm0
    0x66, 0xe7, 0x10,             // out 0x10, eax
    0x89, 0xd0,                   // mov ax, dx
    0xe7, 0x12,                   // out 0x12, ax
    0x81, 0xc2, 0x00, 0x01,       // add dx, 0x100
    0x81, 0xe2, 0x00, 0x3f,       // and dx, 0x3f00
    0x81, 0xca, 0x00, 0x40,       // or dx, 0x4000
    0x8e, 0xda,                   // mov ds, dx
    0xeb, 0xe0,                   // jmp next
];
/// Its second byte makes it a write, and what comes after it reads.
const MOVE: usize = 11;
const READ: [u8; 4] = [0x66, 0xa1, 0x00, 0x00]; // mov eax, [0]

/// The guest's processor by which it reads.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reads {
    /// It stays in the guest until it finds something else.
    Tight,
    /// It leaves for the host at each page.
    Each,
    Wide,
    /// It writes, which is only for memory that stays.
    WideWrite,
    WideSays,
    /// The same, and each time that it can't go on, a thread at another place has its turn.
    InTurns,
    /// It writes zeros and says what is there then.
    WideWriteSays,
    /// It goes there with its next instruction.
    Runs,
}

impl Reads {
    fn code(self) -> Vec<u8> {
        let mut code = READS.to_vec();
        match self {
            Self::Tight => {}
            Self::Each => code[COMPARED..COMPARED + 2].fill(0),
            Self::Wide | Self::WideWrite => {
                code = READS_WIDE.to_vec();
                code[12] += u8::from(self == Self::WideWrite);
                code.push((11i32 - (READS_WIDE.len() as i32 + 1)) as u8);
            }
            Self::WideSays | Self::InTurns => code = SAYS_WIDE.to_vec(),
            Self::WideWriteSays => {
                code = SAYS_WIDE.to_vec();
                code[MOVE + 1] += 1;
                code[MOVE + 5..MOVE + 9].copy_from_slice(&READ);
            }
            Self::Runs => code = vec![0xea, 0x00, 0x00, 0x00, 0x40], // jmp 0x4000:0
        }
        code
    }
}

/// What the guest has said.
#[derive(Default)]
struct Said {
    value: u32,
    own: usize,
    /// When it was read last, at the earliest: once the guest had said what was before it.
    last_own: Option<Instant>,
    spoke: Option<Instant>,
    zeros: usize,
    /// The VMM answers so where nothing is.
    ones: usize,
    later: usize,
    /// The first few that are none of these, and where.
    others: Vec<(u32, u32)>,
    first_gone: Option<Instant>,
    /// A bit for each page that isn't the process' any more.
    gone: u64,
}

#[derive(Default)]
struct Listener(Mutex<Said>);

impl Listener {
    fn said(&self) -> MutexGuard<'_, Said> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl PioDevice for Listener {
    fn pio_read(&self, _offset: u16, _size: usize) -> u32 {
        0
    }

    fn pio_write(&self, offset: u16, _size: usize, value: u32) {
        let mut said = self.said();
        if offset == 0 {
            said.value = value;
            return;
        }
        let (now, found) = (Instant::now(), said.value);
        let before = said.spoke.replace(now);
        if found == OWN | value {
            said.own += 1;
            said.last_own = before;
            return;
        }
        said.first_gone.get_or_insert(now);
        said.gone |= 1 << (((value as usize) - (AT as usize >> 4)) / STEP);
        match found {
            0 => said.zeros += 1,
            u32::MAX => said.ones += 1,
            _ if found == LATER | value => said.later += 1,
            _ if said.others.len() < 8 => said.others.push((found, value)),
            _ => {}
        }
    }

    fn name(&self) -> &'static str {
        "listener"
    }
}

/// If the processor is still at its move, it goes on with that at the same page of the other half, as if it had switched
/// between two threads.
fn switch(partition: &WhpPartition) {
    let names = [WHvX64RegisterRip, WHvX64RegisterRdx];
    let [rip, place] = partition.registers(0, &names).unwrap();
    // SAFETY: both are numbers, whatever they are.
    let (rip, place) = unsafe { (rip.Reg64, place.Reg64) };
    if rip != CODE_AT + MOVE as u64 {
        return;
    }
    let other = (place & 0xffff) ^ (BYTES as u64 >> 5);
    let names = [WHvX64RegisterRdx, WHvX64RegisterDs];
    let values = [WHV_REGISTER_VALUE { Reg64: other }, segment(other << 4, 0xffff, 0x93)];
    partition.set_registers(0, &names, &values).unwrap();
}

struct Places(Window);

impl LostMemory for Places {
    fn fill_in(&self, at: u64) -> bool {
        self.0.fill_in(at)
    }

    fn replace(&self, at: u64) -> Option<Duration> {
        self.0.replace(at, Instant::now())
    }
}

fn read<T: Send>(
    reads: Reads,
    process: BorrowedHandle<'_>,
    address: u64,
    meanwhile: impl FnOnce() -> T + Send,
) -> Option<(Said, WhpExit, T)> {
    read_behind(false, reads, process, address, meanwhile)
}

/// A guest that reads the memory at `address` of a process while `meanwhile` happens. Says what it found and how its
/// processor stopped. `None` on a PC that can't run one. With the window it finds zeros where it can't go on.
fn read_behind<T: Send>(
    has_window: bool,
    reads: Reads,
    process: BorrowedHandle<'_>,
    address: u64,
    meanwhile: impl FnOnce() -> T + Send,
) -> Option<(Said, WhpExit, T)> {
    let vm = vm(1, &reads.code())?;
    const { assert!(CODE_AT + 64 < AT) };
    let listener = Arc::new(Listener::default());
    let mut ports = PioRouterBuilder::new();
    ports.register(0x10, 4, Arc::clone(&listener) as Arc<dyn PioDevice>);
    let (irq, mem, mmio) = (Arc::clone(&vm.irq), Arc::clone(&vm.mem), Arc::clone(&vm.mmio));
    let ports = Arc::new(ports.build().unwrap());
    let mut vcpu = WhpVcpu::new(Arc::clone(&vm.partition), 0, irq, mem, ports, mmio).unwrap();
    start_in_real_mode(&vm.partition, 0, AT).unwrap();
    let memory = WhpForeignMemory::new(Arc::clone(&vm.partition)).unwrap();
    let bytes = BYTES as u64;
    let window = has_window.then(|| {
        let memory = WhpForeignMemory::new(Arc::clone(&vm.partition)).unwrap();
        let window = Window::new(Arc::new(memory), AT..AT + bytes, Arc::default(), Arc::default());
        assert!(window.place(AT, bytes));
        assert_eq!(window.show(ProgramId(1), process, (address, bytes), true), Some(AT));
        Arc::new(Places(window))
    });
    if let Some(window) = &window {
        let window = Arc::downgrade(window);
        vm.partition.set_lost_memory(window);
    } else {
        memory.map(process, address, AT, bytes, true).unwrap();
    }
    let canceller = vcpu.canceller();
    let (exit, result) = std::thread::scope(|scope| {
        let meanwhile = scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            let result = meanwhile();
            canceller.cancel().unwrap();
            result
        });
        let exit = loop {
            match vcpu.run() {
                WhpExit::Handled if reads == Reads::InTurns => switch(&vm.partition),
                WhpExit::Handled => {}
                exit => break exit,
            }
        };
        (exit, meanwhile.join().unwrap())
    });
    // Only now, when nobody reads any more.
    match &window {
        Some(window) => assert!(window.0.close() && window.0.give_up_lost()),
        None => memory.unmap(AT, bytes).unwrap(),
    }
    drop(vcpu);
    Some((std::mem::take(&mut *listener.said()), exit, result))
}

/// `number` and its segment in each page.
fn pattern(number: u32) -> Vec<u8> {
    let mut bytes = vec![0; BYTES];
    for (page, bytes) in bytes.chunks_mut(PAGE).enumerate() {
        let segment = (AT as usize >> 4) + page * STEP;
        bytes[..4].copy_from_slice(&(number | segment as u32).to_le_bytes());
    }
    bytes
}

/// This program once more, as what `role` says.
struct Helper {
    child: Child,
    to: Option<ChildStdin>,
    from: Box<dyn BufRead + Send>,
}

impl Helper {
    fn new(role: &str) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", TEST, "--nocapture", "--test-threads=1"]).env(ROLE, role);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let from = Box::new(BufReader::new(child.stdout.take().unwrap()));
        Self { to: child.stdin.take(), from, child }
    }

    /// The rest of the next line that begins with that. The process is this same program, so its lines are short.
    #[allow(clippy::disallowed_methods)]
    fn answer(&mut self, begins: &str) -> String {
        loop {
            let mut line = String::new();
            assert_ne!(self.from.read_line(&mut line).unwrap(), 0, "it has ended before it said {begins}");
            if let Some(rest) = line.trim_end().strip_prefix(begins) {
                return rest.trim().into();
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_process_of_these_tests() {
    let Ok(role) = std::env::var(ROLE) else { return };
    println!();
    // It must not go on when whoever has started it is gone.
    let wait_for = |what: &str| {
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
            std::process::exit(0);
        }
        assert_eq!(line.trim_end(), what);
    };
    if role == "renders" {
        let card = Card::open(false).unwrap();
        // SAFETY: Windows fills in the description.
        let desc = unsafe { card.adapter.GetDesc1() }.unwrap();
        eprintln!("drawn by {}", String::from_utf16_lossy(&desc.Description).trim_end_matches('\0'));
        let memory = card.memory().unwrap();
        for page in 0..PAGES {
            let segment = (AT as usize >> 4) + page * STEP;
            // SAFETY: the memory is longer than that, and mapped.
            unsafe { memory.start.add(page * PAGE).cast::<u32>().write_volatile(OWN | segment as u32) };
        }
        println!("address {}", memory.start.expose_provenance());
        wait_for("free");
        // It keeps what it had until nobody uses the renderer any more.
        drop((memory, card));
        println!("freed");
        wait_for("never");
        return;
    }
    if let Some(more) = role.strip_prefix("holds ") {
        let own = pattern(OWN);
        // SAFETY: new memory that nobody else has, written in its bounds. It stays until the process ends.
        unsafe {
            let new =
                |bytes| VirtualAlloc(null(), bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast::<u8>();
            let at = new(BYTES);
            assert!(!at.is_null());
            at.copy_from_nonoverlapping(own.as_ptr(), BYTES);
            let more: usize = more.parse().unwrap();
            if more > 0 {
                let rest = new(more);
                assert!(!rest.is_null());
                (0..more).step_by(PAGE).for_each(|place| rest.add(place).write_volatile(1));
            }
            println!("address {}", at.expose_provenance());
        }
        wait_for("never");
        return;
    }
    let mut given = role.strip_prefix("fills ").unwrap().split(' ').map(|n| n.parse::<usize>().unwrap());
    let (number, bytes) = (given.next().unwrap(), given.next().unwrap());
    std::thread::spawn(move || wait_for("never"));
    println!("begins");
    loop {
        // SAFETY: new memory that nobody else has, written in its bounds and given back once.
        unsafe {
            let at = VirtualAlloc(null(), bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            done(!at.is_null());
            for page in 0..bytes / PAGE {
                let value = OTHERS | (number << 24 | page) as u32;
                at.cast::<u8>().add(page * PAGE).cast::<u32>().write_volatile(value);
            }
            done(VirtualFree(at, 0, MEM_RELEASE) != 0);
        }
    }
}

fn rounds() -> Option<usize> {
    std::env::var("GUESTHOUSE_TEST_ROUNDS").ok().map(|rounds| rounds.parse().unwrap())
}

/// Processes that take new memory, write to all of it, and give it back, over and over.
fn others() -> Vec<Helper> {
    let (count, bytes) = if rounds().is_some() { (3, 1usize << 30) } else { (1, 64 << 20) };
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: Windows fills in the structure, which has its size.
    done(unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0);
    let left = status.ullAvailPhys.saturating_sub((count * bytes) as u64);
    assert!(rounds().is_none() || left >= 8 << 30, "the PC has too little memory for this now");
    let all: Vec<_> = (1..=count).map(|number| Helper::new(&format!("fills {number} {bytes}"))).collect();
    all.into_iter()
        .map(|mut one| {
            one.answer("begins");
            one
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    /// Memory of the process alone.
    Private,
    /// The same, and it has a gigabyte more, so that it takes Windows longer to clear it away.
    PrivateOfMany,
    /// Something that this process has open too.
    SharedSection,
    /// Something that only the process has.
    ItsSection,
    Renderer,
    /// Private memory of a process that runs and has pipes, as a guest program's has.
    WithPipes,
    /// The same with a gigabyte more.
    WithPipesAndMany,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Killed,
    GivenBack,
    /// Given back, and the process has something new at the same address.
    Replaced,
}

/// Whoever has the memory, and where.
enum Owner {
    Still(Process),
    Runs(Helper),
}

struct Shown {
    owner: Owner,
    address: u64,
    /// Ours, if we keep it.
    _section: Option<OwnedHandle>,
}

impl Shown {
    fn new(what: What) -> Self {
        let role = match what {
            What::Renderer => Some("renders".into()),
            What::WithPipes => Some("holds 0".into()),
            What::WithPipesAndMany => Some(format!("holds {}", 1 << 30)),
            _ => None,
        };
        if let Some(role) = role {
            let mut owner = Helper::new(&role);
            let address = owner.answer("address").parse().unwrap();
            return Self { owner: Owner::Runs(owner), address, _section: None };
        }
        let process = Process::new();
        if what == What::PrivateOfMany {
            process.fill(None, &vec![1; 1 << 30]);
        }
        let mut ours = None;
        let address = if matches!(what, What::Private | What::PrivateOfMany) {
            process.fill(None, &pattern(OWN))
        } else {
            let section = section(INVALID_HANDLE_VALUE, PAGE_READWRITE, BYTES);
            View::of(&section, FILE_MAP_WRITE).write(&pattern(OWN));
            let address = process.view(&section, 0, PAGE_READWRITE);
            ours = (what == What::SharedSection).then_some(section);
            address
        };
        Self { owner: Owner::Still(process), address, _section: ours }
    }

    fn child(&mut self) -> &mut Child {
        match &mut self.owner {
            Owner::Still(process) => &mut process.0,
            Owner::Runs(helper) => &mut helper.child,
        }
    }

    fn handle(&mut self) -> OwnedHandle {
        self.child().as_handle().try_clone_to_owned().unwrap()
    }

    /// Returns once Windows says that it's done, and says when its pipe ended if it had one.
    fn end(&mut self, what: What, end: End) -> Option<Instant> {
        if end == End::Killed {
            self.child().kill().unwrap();
            let pipe_ended = if let Owner::Runs(helper) = &mut self.owner {
                std::io::copy(&mut helper.from, &mut std::io::sink()).unwrap();
                Some(Instant::now())
            } else {
                None
            };
            self.child().wait().unwrap();
            return pipe_ended;
        }
        match &mut self.owner {
            Owner::Runs(helper) => {
                writeln!(helper.to.as_mut().unwrap(), "free").unwrap();
                helper.answer("freed");
            }
            Owner::Still(process) if matches!(what, What::Private | What::PrivateOfMany) => {
                process.free(self.address);
            }
            Owner::Still(process) => process.unmap(self.address),
        }
        if end == End::Replaced {
            let Owner::Still(process) = &self.owner else { panic!("nobody can put anything there") };
            assert_eq!(process.fill(Some(self.address), &pattern(LATER)), self.address);
        }
        None
    }
}

/// Lets the memory go this way again and again while a guest reads it, and checks that it sees only that process'.
fn goes(what: What, end: End, most: usize) {
    let others = others();
    let count = rounds().unwrap_or(2).min(most);
    let (mut own, mut zeros, mut ones, mut later, mut all_gone) = (0, 0, 0, 0, 0);
    let mut from_the_pipe = Vec::new();
    let (mut earliest, mut stale, mut longest, mut before) = (None::<i128>, None::<i128>, 0, 0);
    for round in 0..count {
        let reads = if round % 2 == 0 { Reads::Tight } else { Reads::Each };
        let mut shown = Shown::new(what);
        let (handle, address) = (shown.handle(), shown.address);
        // The last ones for long enough that the others have had all free memory of the PC once.
        let after = if rounds().is_some() && round + 2 >= count { 3000 } else { 100 };
        let read = read(reads, handle.as_handle(), address, || {
            let begun = Instant::now();
            let pipe_ended = shown.end(what, end);
            let ended = Instant::now();
            std::thread::sleep(Duration::from_millis(after));
            (begun, pipe_ended, ended)
        });
        let Some((said, exit, (begun, pipe_ended, ended))) = read else { return };
        assert_eq!(exit, WhpExit::Cancelled, "{what:?} {end:?}, {reads:?}, round {round}");
        assert!(said.others.is_empty(), "{what:?} {end:?}, {reads:?}, round {round}: {:x?}", said.others);
        assert!(said.later == 0 || end == End::Replaced, "{what:?} {end:?}: {}", said.later);
        let since = |at: Instant| {
            at.checked_duration_since(begun)
                .map_or_else(|| -(begun.duration_since(at).as_micros() as i128), |d| d.as_micros() as i128)
        };
        let ended = since(ended);
        longest = longest.max(ended);
        if let Some(first) = said.first_gone.map(since) {
            earliest = Some(earliest.map_or(first, |earliest| earliest.min(first)));
            before += usize::from(first < ended);
            from_the_pipe.extend(pipe_ended.map(|pipe| first - since(pipe)));
        }
        // Nothing is before all, so this is the longest of those there are.
        stale = stale.max(said.last_own.map(|last| since(last) - ended));
        all_gone += usize::from(said.gone == u64::MAX);
        own += said.own;
        zeros += said.zeros;
        ones += said.ones;
        later += said.later;
    }
    drop(others);
    from_the_pipe.sort_unstable();
    if let (Some(least), Some(most)) = (from_the_pipe.first(), from_the_pipe.last()) {
        let early = from_the_pipe.iter().filter(|&&after| after < 0).count();
        let middle = from_the_pipe[from_the_pipe.len() / 2];
        println!(
            "{what:?}: gone {least} to {most} us after its pipe ended, half of them by {middle}, {early} before that"
        );
    }
    println!(
        "{what:?} {end:?}, {count} times: all pages gone {all_gone} times. The first after {earliest:?} us, {before} \
         times before Windows said it's over, which took up to {longest} us. Its own last read for sure {stale:?} us after that. \
         Read: own {own}, zeros {zeros}, nothing there {ones}, new ones of its own {later}, of others 0"
    );
}

#[test]
fn private_memory_of_a_killed_process() {
    goes(What::Private, End::Killed, 200);
}

#[test]
fn private_memory_of_a_killed_process_that_had_much_more() {
    goes(What::PrivateOfMany, End::Killed, 20);
}

#[test]
fn private_memory_of_a_killed_process_with_pipes() {
    goes(What::WithPipes, End::Killed, 200);
    goes(What::WithPipesAndMany, End::Killed, 50);
}

#[test]
fn private_memory_that_was_given_back() {
    goes(What::Private, End::GivenBack, 200);
}

#[test]
fn private_memory_with_something_new_in_its_place() {
    goes(What::Private, End::Replaced, 50);
}

#[test]
fn a_section_of_a_killed_process() {
    goes(What::ItsSection, End::Killed, 200);
}

#[test]
fn a_section_that_was_given_back() {
    goes(What::ItsSection, End::GivenBack, 200);
}

#[test]
fn a_section_of_a_killed_process_that_somebody_else_has_too() {
    goes(What::SharedSection, End::Killed, 200);
}

#[test]
fn a_section_that_was_given_back_and_somebody_else_has_too() {
    goes(What::SharedSection, End::GivenBack, 200);
}

#[test]
fn memory_of_the_renderer_in_a_killed_process() {
    goes(What::Renderer, End::Killed, 50);
}

#[test]
fn memory_that_the_renderer_gave_back() {
    goes(What::Renderer, End::GivenBack, 50);
}

/// Without this one, that the others see nothing would say nothing.
#[test]
fn a_guest_that_is_shown_another_process_says_so() {
    let process = Process::new();
    let own = process.fill(None, &pattern(OWN));
    let theirs = process.fill(None, &pattern(OTHERS));
    for reads in [Reads::Tight, Reads::Each] {
        let wait = || std::thread::sleep(Duration::from_millis(100));
        let Some((said, exit, ())) = read(reads, process.0.as_handle(), own, wait) else { return };
        assert_eq!((said.others.len(), said.gone, exit), (0, 0, WhpExit::Cancelled));
        assert_eq!(said.own > 0, reads == Reads::Each);
        let Some((said, exit, ())) = read(reads, process.0.as_handle(), theirs, wait) else { return };
        assert_eq!((said.others[0], exit), ((OTHERS | 0x4000, 0x4000), WhpExit::Cancelled));
        assert_eq!((said.own, said.gone), (0, u64::MAX));
    }
}

/// A wide read without the VMM's window. `replaced.rs` has it with the window.
#[test]
#[ignore = "it only says what happens"]
fn a_wide_read_of_memory_that_has_gone() {
    for end in [End::Killed, End::GivenBack] {
        let mut shown = Shown::new(What::Private);
        let (handle, address) = (shown.handle(), shown.address);
        let read = read(Reads::Wide, handle.as_handle(), address, || {
            std::thread::sleep(Duration::from_millis(100));
            let _ = shown.end(What::Private, end);
            std::thread::sleep(Duration::from_millis(100));
        });
        let Some((_, exit, ())) = read else { return };
        println!("{end:?}: {exit:?}");
    }
    let process = Process::new();
    let section = section(INVALID_HANDLE_VALUE, PAGE_READWRITE, BYTES);
    let address = process.view(&section, 0, PAGE_READONLY);
    let wait = || std::thread::sleep(Duration::from_millis(100));
    let Some((_, exit, ())) = read(Reads::WideWrite, process.0.as_handle(), address, wait) else { return };
    println!("A wide write to read-only memory: {exit:?}");
}
