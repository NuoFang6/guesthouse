//! What the log says of work that used memory that isn't there.

use super::memory::{Map, make_resident, paging_queue, reserve, update};
use super::*;

const SIZE: u64 = 0x1_0000;

/// A program with a device, and an allocation whose addresses the test chooses the fate of.
struct Scene {
    guest: Guest,
    device: u32,
    context: u32,
    fence: u32,
    queue: u32,
    allocation: u32,
    /// Where it's mapped.
    at: u64,
}

impl Scene {
    fn new(mut guest: Guest) -> Self {
        let device = guest.device();
        let (context, fence) = (guest.context(device), guest.fence(device).handle);
        let allocation = guest.allocation(device, SIZE);
        let queue = paging_queue(&mut guest, device).0;
        let map = Map { queue, base: 0, allocation, first_page: 0, pages: SIZE / PAGE, protection: 1 };
        let at = u64_at(&guest.ask(&map.message()), 0).unwrap();
        assert_ne!(at, 0);
        Self { guest, device, context, fence, queue, allocation, at }
    }

    fn change(&mut self, operation: [u64; 8]) {
        let update = update(self.device, self.context, self.fence, &[operation]);
        assert_eq!(self.guest.status(&update), Status::SUCCESS);
    }

    fn destroy(&mut self, flags: u32) {
        let gone = destroy_allocations(self.device, 0, &[self.allocation]).u32(12, flags);
        assert_eq!(self.guest.status(&gone), Status::SUCCESS);
    }

    /// The lines if the card finds nothing so far into the mapping.
    fn miss(&self, into: u64) -> Vec<String> {
        let address = self.at + into;
        self.guest.standin.miss(self.device, address);
        let session = &self.guest.program.session;
        let objects = lock(&session.objects);
        let lines = session.fault_in_words(&objects, objects.device(self.device).unwrap());
        assert!(lines.last().unwrap().starts_with("its memory now: "), "{lines:?}");
        for line in &lines {
            assert!(line.len() < 260, "the VMM cuts it off: {line}");
            assert!(!line.contains(&format!("{address:x}")), "no address is told: {line}");
            assert!(!line.contains(&format!("{:x}", self.at)), "no address is told: {line}");
        }
        lines
    }

    /// What is said of the place.
    fn place(&self, into: u64) -> String {
        without_times(&self.miss(into)[1])
    }

    /// What is said between the place and the memory that there is.
    fn more(&self, into: u64) -> Vec<String> {
        let lines = self.miss(into);
        lines[2..lines.len() - 1].iter().map(|line| without_times(line)).collect()
    }
}

/// How long ago differs from run to run.
fn without_times(line: &str) -> String {
    let words = line.split(' ').collect::<Vec<_>>();
    let is_time = |at: usize| words.get(at + 1) == Some(&"ms");
    let each = words.iter().enumerate().map(|(at, word)| if is_time(at) { "N" } else { word });
    each.collect::<Vec<_>>().join(" ")
}

#[test]
fn a_fault_is_told_with_all_that_windows_knows() {
    for (guest, bits) in [(Guest::new(Vendor::Amd), 64), (Guest::of_32_bits(Vendor::Amd), 32)] {
        let mut scene = Scene::new(guest);
        let lines = scene.miss(0x1234);
        let first = "the fault: a write, found by the PC's part for the card's memory accesses, flags 0x21, error 0x0, \
                     stage 6, binding 0x0, draw 0x0. The program has ";
        assert_eq!(lines[0], format!("{first}{bits} bits"));
        assert!(
            lines[1].contains(", 0x234 into its page: 0x1234 into 0x10000 bytes mapped "),
            "{}",
            lines[1]
        );
        let memory = lines.last().unwrap();
        assert!(memory.ends_with("The guest asked for no flush lately"), "{memory}");
        let flush = Message::new(Command::FlushDevice).u32(0, scene.device).u32(4, 4);
        assert_eq!(scene.guest.status(&flush), Status::SUCCESS);
        assert!(scene.miss(0).last().unwrap().ends_with(" ms ago, reason 4"));
        // The device is told of as failed, and only once.
        assert_eq!(scene.guest.window.failures.load(Ordering::Relaxed), 0);
        assert!(scene.guest.program.health().look() && scene.guest.program.health().look());
        assert_eq!(scene.guest.window.failures.load(Ordering::Relaxed), 1);
        scene.guest.finish();
    }
}

#[test]
fn windows_may_not_know_where_it_was() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let words = |guest: &Guest| {
        let session = &guest.program.session;
        let objects = lock(&session.objects);
        session.fault_in_words(&objects, objects.device(device).unwrap())
    };
    assert_eq!(words(&guest)[0], "the fault: Windows says 0xc000000d and no more");
    guest.standin.miss(device, 0);
    assert_eq!(words(&guest)[1], "where the fault was: Windows doesn't know the address");
    guest.finish();
}

#[test]
fn the_log_says_what_is_or_was_at_the_place_of_a_fault() {
    let mapped = "0x1000 into 0x10000 bytes mapped N ms ago";
    let place = |scene: &Scene| scene.place(0x1000).split_once("its page: ").unwrap().1.to_owned();

    let mut scene = Scene::new(Guest::new(Vendor::Amd));
    assert!(place(&scene).ends_with(". Its memory is there, NEVER made resident"), "{}", place(&scene));
    assert!(place(&scene).starts_with(mapped));
    scene.guest.standin.hold_work(true);
    let resident = make_resident(scene.device, scene.queue, &[scene.allocation]);
    assert_eq!(status_at(&scene.guest.ask(&resident), 16), Status(0x103));
    assert!(place(&scene).ends_with("made resident N ms ago, later, which ISN'T DONE"), "{}", place(&scene));
    scene.guest.standin.hold_work(false);
    assert!(place(&scene).ends_with("made resident N ms ago, later, which is done"), "{}", place(&scene));
    let evict = Message::new(Command::Evict).u32(0, scene.device).u32(4, 0).u32(8, 1);
    scene.guest.ask(&evict.then_u32(&[scene.allocation]));
    assert!(place(&scene).ends_with(". Its memory is there, EVICTED N ms ago"), "{}", place(&scene));
    scene.destroy(1);
    let gone = "Its memory was destroyed N ms ago, with the guest's flags 0x1, EVICTED N ms ago";
    assert!(place(&scene).ends_with(gone), "{}", place(&scene));
    scene.guest.finish();

    // Taken back, by a change or by giving the addresses back, or something else is there now.
    let mut scene = Scene::new(Guest::new(Vendor::Amd));
    scene.change([1, scene.at, SIZE, 0, 0, 0, 0, 0]);
    let start = "it was UNMAPPED N ms ago by a change of addresses. Before, 0x1000 into 0x10000 bytes";
    assert!(place(&scene).starts_with(start), "{}", place(&scene));
    let other = scene.guest.allocation(scene.device, SIZE);
    scene.change([0, scene.at, PAGE * 2, u64::from(other), 0, 0, 0, 0]);
    assert!(place(&scene).starts_with("0x1000 into 0x2000 bytes mapped"), "{}", place(&scene));
    scene.change([2, scene.at + SIZE * 4, SIZE, scene.at, 0, 0, 0, 0]);
    assert!(place(&scene).ends_with("mapped N ms ago as a copy of others"), "{}", place(&scene));
    scene.guest.finish();

    let mut scene = Scene::new(Guest::new(Vendor::Amd));
    let free = Message::new(Command::FreeGpuAddresses).u64(8, scene.at).u64(16, SIZE);
    assert_eq!(scene.guest.status(&free), Status::SUCCESS);
    let start = "it was UNMAPPED N ms ago by the guest's freeing them. Before, 0x1000 into";
    assert!(place(&scene).starts_with(start), "{}", place(&scene));
    scene.guest.finish();

    // Where nothing was, and where addresses are only set aside.
    let mut scene = Scene::new(Guest::new(Vendor::Amd));
    let past = scene.place(SIZE + 0x3000);
    assert!(
        past.ends_with("nothing was ever mapped there. It's 0x3000 past the end of what is mapped before it"),
        "{past}"
    );
    let base = u64_at(&scene.guest.ask(&reserve(0, 0x10_0000)), 0).unwrap();
    let aside = scene.place(base.wrapping_sub(scene.at));
    assert!(aside.contains("nothing was ever mapped there, it's only set aside"), "{aside}");
    scene.guest.finish();
}

/// Work may come too early for what is there now, or too late for what was there before.
#[test]
fn the_log_says_what_was_there_before_and_who_waited() {
    let mut scene = Scene::new(Guest::new(Vendor::Amd));
    let paging =
        |last| format!("a paging queue is at 1 of 1. Its last answer was 0x103 with the value 1, to {last}");
    let start = Instant::now();
    while !lock(&scene.guest.program.session.objects).paging_queues[&scene.queue].is_through() {
        assert!(start.elapsed() < Duration::from_secs(20));
    }
    assert_eq!(scene.more(0x1000), [paging("MapGpuAddresses")], "nothing was there before");

    // Something else takes the place of memory that is gone.
    scene.destroy(0);
    let other = scene.guest.allocation(scene.device, SIZE);
    scene.guest.standin.hold_paging(true);
    let map =
        Map { queue: scene.queue, base: scene.at, allocation: other, first_page: 0, pages: 2, protection: 1 };
    assert_eq!(u64_at(&scene.guest.ask(&map.message()), 8), Ok(2));
    assert_eq!(scene.guest.status(&submit(scene.context, &empty_work())), Status::SUCCESS);
    let before = "at the same place before that: 0x1000 into 0x10000 bytes mapped N ms ago. Its memory was destroyed N \
                  ms ago, with the guest's flags 0x0, NEVER made resident";
    assert_eq!(
        scene.more(0x1000),
        [
            before.to_owned(),
            paging("MapGpuAddresses").replace("1 of 1", "1 of 2").replace("value 1", "value 2"),
            "a context got 1 pieces of work, the last N ms ago, and waited for these values: 0 by the guest and 2 by us"
                .into(),
        ]
    );
    scene.guest.standin.hold_paging(false);
    scene.guest.finish();
}

/// It's answered at once either way, and the log says which it was.
#[test]
fn a_flush_is_answered_at_once_and_told() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let flush = Message::new(Command::FlushDevice).u32(0, device).u32(4, 4);
    let said = |guest: &Guest, what: &str| {
        let line = format!("a device is to be flushed, reason 4, and the card {what}");
        lock(&guest.program.session.odd).contains(&line)
    };
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    assert_eq!(guest.status(&flush), Status::SUCCESS);
    assert!(said(&guest, "has nothing left to do for it"));
    guest.standin.hold_work(true);
    assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
    let begun = Instant::now();
    assert_eq!(guest.status(&flush), Status::SUCCESS);
    assert!(begun.elapsed() < Duration::from_secs(2));
    assert!(said(&guest, "may still work for it"));
    guest.standin.hold_work(false);
    // A device that isn't there, and a message that is too short, get the same answer as ever.
    for odd in
        [Message::new(Command::FlushDevice).u32(0, 0x1234).u32(4, 4), Message::new(Command::FlushDevice)]
    {
        assert_eq!(guest.status(&odd), Status::SUCCESS);
    }
    guest.finish();
}
