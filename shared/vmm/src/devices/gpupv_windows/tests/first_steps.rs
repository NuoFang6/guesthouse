// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The first things that are done with a real card, without a guest: to read what it says about itself, to make a few
//! objects on it and take them back, and to have one program open what another one shares. The card never gets any
//! work here.
//!
//! In a usual run of the tests the stand-in takes both steps. With `GUESTHOUSE_GPU_CARD=amd` (or `nvidia`, not yet
//! tested) it's the PC's own card, `GUESTHOUSE_GPU_STEP` is `read`, `objects` or `share`, and `GUESTHOUSE_GPU_LOG`
//! names a file that isn't there yet. Each line is on the disk before what it announces is done, so the log is always
//! complete up to there.

use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write;

use super::*;
use crate::pci::PciDevice;

/// A fence says when it's done.
const PENDING: u32 = 0x103;
/// How much of the card's memory the program may have. These steps need next to none.
const MOST_MEMORY: u64 = 64 << 20;

struct Steps {
    log: File,
    guest: Guest,
    program: u32,
}

impl Steps {
    fn begin(kernel: Kernel, vendor: Vendor, log: &Path) -> Self {
        let mut log = OpenOptions::new().write(true).create_new(true).open(log).unwrap();
        note(&mut log, format_args!("to do: start a jailed process that opens the card"));
        let guest = Guest::made(kernel, vendor, None, Some(MOST_MEMORY));
        // As a Linux guest does, which may ask for the name of its driver.
        guest.card.render().config_write(212, 4, 1);
        let program = guest.program();
        Self { log, guest, program }
    }

    fn note(&mut self, what: impl Display) {
        note(&mut self.log, what);
    }

    fn ask(&mut self, what: &str, message: &Message) -> Vec<u8> {
        self.ask_of(self.program, what, message)
    }

    fn ask_of(&mut self, program: u32, what: &str, message: &Message) -> Vec<u8> {
        self.note(format_args!("to do: {what}"));
        self.guest.ask(program, message)
    }

    fn status(&mut self, what: &str, message: &Message) {
        self.status_of(self.program, what, message);
    }

    fn status_of(&mut self, program: u32, what: &str, message: &Message) {
        let status = u32_at(&self.ask_of(program, what, message), 0).unwrap();
        self.note(format_args!("  done: {status:#x}"));
        assert_eq!(status, 0, "{what}");
    }

    /// What the card says about itself. Its driver's own data isn't asked for.
    fn read(&mut self) {
        let identity = self.ask("the card's name", &Message::new(Command::GetAdapterIdentity));
        assert!(identity.len() > 32, "the process didn't start, or has no card");
        self.note(format_args!("  the process is number {}", self.guest.windows_number(self.program)));
        let questions = [
            ("the kind of adapter", 15, 4),
            ("the driver's model", 13, 4),
            ("the driver's version", 49, 8),
            ("the numbers on the bus", 31, 28),
            ("the sizes of its memory", 3, 24),
            ("the driver for Linux guests", 1, 4 + 520),
        ];
        for (what, kind, size) in questions {
            let ask = Message::new(Command::QueryAdapter).u32(0, kind).u32(4, size as u32);
            // Which driver: the one for Direct3D 12. The others only have room for an answer.
            let ask = ask.u32(8, if kind == 1 { 3 } else { 0 }).room_for(8 + size);
            let answer = self.ask(what, &ask);
            let status = u32_at(&answer, 0).unwrap();
            let data = answer.get(4..4 + size).unwrap_or_default();
            let said = if kind == 1 { text(&data[4.min(data.len())..]) } else { words(data) };
            self.note(format_args!("  {status:#x}: {said}"));
        }
        for node in 0..64 {
            let answer = self.ask("an engine", &Message::new(Command::DescribeNode).u32(0, node));
            if u32_at(&answer, answer.len() - 4) != Ok(0) {
                self.note(format_args!("  there are {node}"));
                assert_ne!(node, 0);
                break;
            }
            self.note(format_args!("  engine {node} is of kind {}", u32_at(&answer, 0).unwrap()));
        }
        self.memory();
    }

    fn memory(&mut self) {
        for (group, name) in [(0, "the card's memory"), (1, "the PC's memory for the card")] {
            let ask = Message::new(Command::QueryVideoMemory).u32(4, group).u32(8, 0);
            let answer = self.ask(name, &ask);
            let [budget, used] = [0, 8].map(|at| u64_at(&answer, at).unwrap());
            self.note(format_args!("  this program may have {budget:#x} bytes and has {used:#x}"));
            assert!(budget <= MOST_MEMORY);
        }
    }

    /// A device, a fence that only the processor raises, a queue for paging that gets nothing to do, and addresses
    /// with nothing behind them.
    fn objects(&mut self) {
        let device =
            u32_at(&self.ask("a device", &Message::new(Command::CreateDevice).u32(0, 0)), 0).unwrap();
        self.note(format_args!("  device {device:#x}"));
        assert_ne!(device, 0);
        self.state(device);

        let made = self.ask("a fence", &create_fence(device));
        let [fence, number] = [0, 4].map(|at| u32_at(&made, at).unwrap());
        self.note(format_args!("  fence {fence:#x}, shared as {number:#x}"));
        assert!(fence != 0 && number != 0);
        let at = u64_at(&made, 16).unwrap();
        assert_eq!((at % PAGE, self.guest.mapped.read(at)), (0, 0));
        self.status("wait for 7 in the fence", &wait_on_cpu(device, fence, 7, 0xE));
        self.status("raise the fence to 7", &raise(device, fence, 7));
        self.guest.wait_for(|packet| (packet.payload == wake(0xE)).then_some(()));
        self.note("  the wait ended");
        assert_eq!(self.guest.mapped.read(at), 7);
        self.note("  the guest would read 7");

        let ask = Message::new(Command::CreatePagingQueue).u32(0, device).u32(4, 0);
        let made = self.ask("a queue for paging", &ask);
        let [paging, paged] = [0, 4].map(|at| u32_at(&made, at).unwrap());
        self.note(format_args!("  queue {paging:#x}"));
        assert_ne!(paging, 0);
        self.memory();
        self.addresses(device, paging, paged);
        self.counted(&[self.program]);
        self.state(device);

        self.status("take the queue back", &Message::new(Command::DestroyPagingQueue).u32(0, paging));
        self.status("take the fence back", &Message::new(Command::DestroySyncObject).u32(0, fence));
        self.status("take the device back", &Message::new(Command::DestroyDevice).u32(0, device));
    }

    /// A second program in a process of its own opens the first one's fence. It gets that by a handle from the VMM, and
    /// Windows makes no number for it. The fence is there until both have given it back.
    fn share(&mut self) {
        let (first, second) = (self.program, self.guest.program());
        let ours = self.device(first, "a device");
        let theirs = self.device(second, "a device of a second program");
        self.note(format_args!("  the second process is number {}", self.guest.windows_number(second)));
        let made = self.ask("a fence", &create_fence(ours));
        let [fence, number] = [0, 4].map(|at| u32_at(&made, at).unwrap());
        assert!(fence != 0 && number != 0);
        let opened = self.ask_of(second, "open it in the second program", &open_fence(theirs, number));
        let (same, status) = (u32_at(&opened, 0).unwrap(), u32_at(&opened, 4).unwrap());
        self.note(format_args!("  {status:#x}, and there it's {same:#x}"));
        assert_eq!(status, 0);
        let (one, other) = ((first, ours, fence), (second, theirs, same));
        for (value, waits, raises) in [(7, other, one), (8, one, other)] {
            let wait = wait_on_cpu(waits.1, waits.2, value, value);
            self.status_of(waits.0, &format!("wait for {value} in one program"), &wait);
            let raise = raise(raises.1, raises.2, value);
            self.status_of(raises.0, &format!("raise it to {value} in the other"), &raise);
            self.guest.wait_for(|packet| (packet.payload == wake(value)).then_some(()));
            self.note("  the wait ended");
        }
        self.counted(&[first, second]);
        self.status("take the first one's back", &Message::new(Command::DestroySyncObject).u32(0, fence));
        let last = raise(theirs, same, 9);
        self.status_of(second, "raise it to 9, though who made it has given it back", &last);
        for (program, device) in [(second, theirs), (first, ours)] {
            self.state_of(program, device);
            let gone = Message::new(Command::DestroyDevice).u32(0, device);
            self.status_of(program, "take a device back, with what is on it", &gone);
        }
        self.guest.end(second);
    }

    /// What the process that starts the programs says of the card. It counts the card's resets and the memory of each
    /// program's process, and the programs are ended if it stops.
    fn counted(&mut self, programs: &[u32]) {
        self.note("to do: wait for two more counts of the card's resets, and of each process' memory");
        let numbers: Vec<u32> = programs.iter().map(|&program| self.guest.windows_number(program)).collect();
        let starter = &self.guest.card.programs.common().starter;
        let (begun, first) = (Instant::now(), starter.times());
        let of_each = loop {
            let looked: Option<Vec<_>> = numbers.iter().map(|&number| starter.memory_of(number)).collect();
            match looked {
                Some(looked) if starter.times() >= first + 2 => break looked,
                _ => assert!(begun.elapsed() < PATIENCE, "nobody counts"),
            }
            thread::sleep(Duration::from_millis(20));
        };
        self.note(format_args!("  counted after {} ms", begun.elapsed().as_millis()));
        for (number, memory) in numbers.into_iter().zip(of_each) {
            match memory {
                Some(bytes) => {
                    self.note(format_args!("  process {number} has {bytes:#x} bytes for the card"))
                }
                None => self.note(format_args!("  Windows doesn't say what process {number} has")),
            }
        }
    }

    fn device(&mut self, program: u32, whose: &str) -> u32 {
        let made = self.ask_of(program, whose, &Message::new(Command::CreateDevice).u32(0, 0));
        let device = u32_at(&made, 0).unwrap();
        assert_ne!(device, 0, "{whose}");
        device
    }

    /// Sets addresses aside in every way there is and gives them back at once. Windows' header has three kinds,
    /// and its documentation only the first. A guest's Windows needs one of them for its screen's surface.
    /// The first is made to read as zeroes before that, by the queue, whose fence says when it's done.
    fn addresses(&mut self, device: u32, paging: u32, paged: u32) {
        const BYTES: u64 = 0x13_0000;
        const ZERO: u64 = 1 << 2;
        let mut taken = Vec::new();
        for (kind, name) in [(0, "without access"), (1, "that read as zeroes"), (2, "without a use yet")] {
            let ask = Message::new(Command::ReserveGpuAddresses).u64(32, BYTES).u64(40, kind).u64(64, 0);
            let at = u64_at(&self.ask(&format!("addresses {name}"), &ask), 0).unwrap();
            if at == 0 {
                self.note("  refused");
                continue;
            }
            self.note(format_args!("  at {at:#x}"));
            if kind == 0 {
                let map = Message::new(Command::MapGpuAddresses).u32(0, paging).u64(8, at);
                let map = map.u32(32, 0).u64(48, BYTES / PAGE).u64(56, ZERO).u64(96, 0);
                let answer = self.ask("have them read as zeroes", &map);
                let (fence, status) = (u64_at(&answer, 8).unwrap(), u32_at(&answer, 16).unwrap());
                self.note(format_args!("  {status:#x}, done at {fence}"));
                if status == PENDING {
                    self.status("wait for that", &wait_on_cpu(device, paged, fence, 0xF));
                    self.guest.wait_for(|packet| (packet.payload == wake(0xF)).then_some(()));
                    self.note("  it's done");
                }
            }
            let free = Message::new(Command::FreeGpuAddresses).u64(8, at).u64(16, BYTES);
            self.status("give them back", &free);
            taken.push(kind);
        }
        assert!(taken.contains(&0), "the kind that a surface in the guest's own pages gets");
    }

    /// Whether Windows thinks that the device is well.
    fn state(&mut self, device: u32) {
        self.state_of(self.program, device);
    }

    fn state_of(&mut self, program: u32, device: u32) {
        const RUNS: u32 = 1;
        let ask = Message::new(Command::Unknown(28)).u32(0, device).u32(4, 1);
        let answer = self.ask_of(program, "the device's state", &ask);
        let state = u32_at(&answer, 8).unwrap();
        self.note(format_args!("  state {state}, where {RUNS} is well"));
        assert_eq!(state, RUNS);
    }

    fn end(mut self) {
        let begun = Instant::now();
        self.note("to do: end the process");
        self.guest.end(self.program);
        self.guest.is_at_rest();
        self.note(format_args!("  it ended after {} ms, and nothing is left", begun.elapsed().as_millis()));
        self.note("this step is done");
    }
}

/// Writes a line, and waits until the disk has it.
fn note(log: &mut File, what: impl Display) {
    writeln!(log, "{what}").unwrap();
    log.sync_all().unwrap();
}

fn words(data: &[u8]) -> String {
    data.as_chunks::<4>().0.iter().map(|word| format!("{:#x} ", u32::from_le_bytes(*word))).collect()
}

/// A path that ends in a zero.
fn text(data: &[u8]) -> String {
    let units = data.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit));
    String::from_utf16_lossy(&units.take_while(|&unit| unit != 0).collect::<Vec<_>>())
}

fn wake(event: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    guesthouse_messages::notice::Notice::WakeEvent { event, release: 1 }.encode(&mut bytes);
    bytes
}

fn take(step: &str, kernel: Kernel, vendor: Vendor, log: &Path) {
    let mut steps = Steps::begin(kernel, vendor, log);
    match step {
        "read" => steps.read(),
        "objects" => steps.objects(),
        "share" => steps.share(),
        other => panic!("there is no step {other}"),
    }
    steps.end();
}

#[test]
fn a_card_is_read_and_then_a_few_objects_are_made_on_it() {
    let given = |name: &str| std::env::var(name).ok();
    let (kernel, vendor) = match given("GUESTHOUSE_GPU_CARD").as_deref() {
        None => {
            let folder = tempfile::tempdir().unwrap();
            for vendor in [Vendor::Amd, Vendor::Nvidia] {
                for step in ["read", "objects", "share"] {
                    let log = folder.path().join(format!("{step}-{vendor:?}.txt"));
                    take(step, Kernel::StandIn, vendor, &log);
                    let said = std::fs::read_to_string(&log).unwrap();
                    assert!(said.ends_with("this step is done\n"), "{said}");
                }
            }
            return;
        }
        Some("standin") => (Kernel::StandIn, Vendor::Amd),
        Some("amd") => (Kernel::Windows, Vendor::Amd),
        Some("nvidia") => (Kernel::Windows, Vendor::Nvidia),
        Some(other) => panic!("no card is called {other}"),
    };
    let step = given("GUESTHOUSE_GPU_STEP").expect("GUESTHOUSE_GPU_STEP: read, objects or share");
    let log = given("GUESTHOUSE_GPU_LOG").expect("GUESTHOUSE_GPU_LOG: a file that isn't there yet");
    take(&step, kernel, vendor, Path::new(&log));
}
