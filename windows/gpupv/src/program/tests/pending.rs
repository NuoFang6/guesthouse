//! Work that comes while something is pending: for several contexts, on several devices, with little room left, and
//! what the log says of it.

use super::memory::{make_resident, paging_queue};
use super::paging::{map, said};
use super::work::{queue, submit_to_queue};
use super::*;
use crate::kernel::Call;
use crate::program::backlog::EACH;

const SIZE: u64 = 0x1_0000;

/// A context's or a hardware queue's work, whichever this vendor's programs use, and what gets it.
fn engine(guest: &mut Guest, vendor: Vendor, device: u32) -> (u32, Message) {
    let context = guest.context(device);
    if vendor == Vendor::Amd {
        return (context, submit(context, &empty_work()));
    }
    let its = guest.allocation(device, PAGE);
    let its = queue(guest, context, its).handle;
    (its, submit_to_queue(its, 1, 0x10_0000, &[]))
}

/// The same work for each of these.
fn submit_to(contexts: &[u32]) -> Message {
    let work = submit(contexts[0], &empty_work()).u32(24, contexts.len() as u32);
    contexts.iter().enumerate().fold(work, |work, (place, &context)| work.u32(28 + 4 * place, context))
}

/// What a message takes of the room for queued work, for so many contexts.
fn room_for(message: &Message, contexts: usize) -> u64 {
    (contexts * (EACH + message.bytes.len())) as u64
}

fn queued(guest: &Guest) -> u64 {
    guest.program.session.purse.used(Goods::Queued)
}

/// How much more may be queued, beside what the process has put by.
fn leave(guest: &Guest, bytes: u64) {
    guest.window.left[Goods::Queued as usize].store(bytes, Ordering::Relaxed);
}

/// Sends work for so many contexts. Gives its status, what Windows was asked for meanwhile, and for how many fences
/// there was room taken.
fn give(guest: &mut Guest, work: &Message, contexts: usize) -> (Status, Vec<Call>, u64) {
    let (calls, before) = (guest.standin.calls().len(), queued(guest));
    let status = guest.status(work);
    let of_work = if status == Status::SUCCESS { room_for(work, contexts) } else { 0 };
    let waits = (queued(guest) - before - of_work) / EACH as u64;
    (status, guest.standin.calls().split_off(calls), waits)
}

/// Runs a test's scene in a process of its own, which is this program again, and gives what its guests' programs say in
/// the log. In that process it gives nothing.
fn log_of(test: &str, scene: impl FnOnce()) -> Option<Vec<String>> {
    const ALONE: &str = "GUESTHOUSE_TEST_LOG_ALONE";
    if std::env::var_os(ALONE).is_some() {
        scene();
        return None;
    }
    let name = format!("program::tests::pending::{test}");
    let mut again = std::process::Command::new(std::env::current_exe().unwrap());
    let ended = again.args(["--exact", &name, "--nocapture"]).env(ALONE, "1").output().unwrap();
    let (out, log) = (String::from_utf8_lossy(&ended.stdout), String::from_utf8_lossy(&ended.stderr));
    assert!(ended.status.success() && out.contains("1 passed"), "{out}{log}");
    let of_programs = log.lines().filter_map(|line| line.strip_prefix("guesthouse-gpu-program: "));
    Some(of_programs.map(Into::into).collect())
}

/// Each of them has its waits before the work, one for each value that it doesn't wait for yet.
#[test]
fn each_context_that_work_is_for_waits_for_all_that_is_pending() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let contexts = [(); 3].map(|()| guest.context(device));
    let later = guest.context(device);
    let allocation = guest.allocation(device, SIZE);
    let queues = [(); 2].map(|()| paging_queue(&mut guest, device));
    let work = submit_to(&contexts);
    let all_wait = vec![Call::WaitOnGpu, Call::WaitOnGpu, Call::WaitOnGpu, Call::Submit];
    assert_eq!(give(&mut guest, &work, 3), (Status::SUCCESS, vec![Call::Submit], 0), "nothing is pending");

    guest.standin.hold_paging(true);
    for (paging, ..) in queues {
        map(&mut guest, paging, allocation);
    }
    assert_eq!(give(&mut guest, &work, 3), (Status::SUCCESS, all_wait.clone(), 3 * 2));
    assert_eq!(give(&mut guest, &work, 3), (Status::SUCCESS, vec![Call::Submit], 0), "they wait already");
    map(&mut guest, queues[1].0, allocation);
    assert_eq!(give(&mut guest, &work, 3), (Status::SUCCESS, all_wait.clone(), 3), "for the new value alone");
    // One of them has asked for one of two new values itself.
    let value = map(&mut guest, queues[0].0, allocation);
    map(&mut guest, queues[1].0, allocation);
    assert_eq!(guest.status(&wait_on_gpu(contexts[1], &[queues[0].1], &[value])), Status::SUCCESS);
    assert_eq!(give(&mut guest, &work, 3), (Status::SUCCESS, all_wait, 2 + 1 + 2));
    // What these wait for says nothing of another context.
    let alone = submit(later, &empty_work());
    let waits = vec![Call::WaitOnGpu, Call::Submit];
    assert_eq!(give(&mut guest, &alone, 1), (Status::SUCCESS, waits, 2));

    assert!(contexts.iter().chain([&later]).all(|&context| !guest.standin.is_through(context)));
    guest.standin.hold_paging(false);
    assert!(contexts.iter().chain([&later]).all(|&context| guest.standin.is_through(context)));
    guest.finish();
}

/// Until then the work is passed on as it comes, and the log says so.
#[test]
fn work_gets_its_wait_once_there_is_room_for_it() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::new(vendor);
        let device = guest.device();
        let allocation = guest.allocation(device, SIZE);
        let (engine, work) = engine(&mut guest, vendor, device);
        let paging = paging_queue(&mut guest, device).0;
        guest.standin.hold_paging(true);
        map(&mut guest, paging, allocation);
        leave(&guest, room_for(&work, 1) + EACH as u64 - 1);
        for done in 1..=3 {
            let (status, calls, waits) = give(&mut guest, &work, 1);
            assert_eq!((status, calls.len(), waits), (Status::SUCCESS, 1, 0), "{vendor:?}: {calls:?}");
            assert_eq!(guest.standin.submitted().len(), done);
            assert!(guest.standin.is_through(engine), "{vendor:?}: nothing holds it up");
            guest.program.session.look_at_queues();
            assert_eq!(queued(&guest), 0);
        }
        let line = "there's no room for work to wait for a paging queue, so it's passed on now";
        assert!(lock(&guest.program.session.odd).contains(line));
        assert_eq!(said(&guest)[..2], [3, 3]);
        leave(&guest, PLENTY);
        let (status, calls, waits) = give(&mut guest, &work, 1);
        assert_eq!((status, calls.len(), waits), (Status::SUCCESS, 2, 1), "{vendor:?}: {calls:?}");
        assert!(!guest.standin.is_through(engine));
        guest.standin.hold_paging(false);
        assert!(guest.standin.is_through(engine));
        guest.finish();
    }
}

/// With room for one wait the first of them waits, and the work goes to both.
#[test]
fn each_of_several_contexts_waits_if_there_is_room_for_its_wait() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let contexts = [(); 2].map(|()| guest.context(device));
    let allocation = guest.allocation(device, SIZE);
    let paging = paging_queue(&mut guest, device).0;
    guest.standin.hold_paging(true);
    map(&mut guest, paging, allocation);
    let work = submit_to(&contexts);
    leave(&guest, room_for(&work, 2) + 2 * EACH as u64 - 1);
    let one_waits = (Status::SUCCESS, vec![Call::WaitOnGpu, Call::Submit], 1);
    assert_eq!(give(&mut guest, &work, 2), one_waits);
    assert_eq!(contexts.map(|context| guest.standin.is_through(context)), [false, true]);
    // The next time it's the second one's turn, as the first waits already.
    leave(&guest, PLENTY);
    assert_eq!(give(&mut guest, &work, 2), one_waits);
    assert_eq!(contexts.map(|context| guest.standin.is_through(context)), [false, false]);
    guest.standin.hold_paging(false);
    assert_eq!(contexts.map(|context| guest.standin.is_through(context)), [true, true]);
    guest.program.session.look_at_queues();
    assert_eq!(queued(&guest), 0, "the waits' room comes back too");
    guest.finish();
}

/// Each device's work waits for that device's changes alone.
#[test]
fn a_change_on_one_device_does_not_hold_up_anothers_work() {
    for vendor in [Vendor::Amd, Vendor::Nvidia] {
        let mut guest = Guest::new(vendor);
        let devices = [guest.device(), guest.device()];
        let [one, other] = devices.map(|device| {
            let (engine, work) = engine(&mut guest, vendor, device);
            let (paging, allocation) = (paging_queue(&mut guest, device).0, guest.allocation(device, SIZE));
            (engine, work, paging, allocation)
        });
        // The other's own change is done.
        map(&mut guest, other.2, other.3);
        let own = guest.program.session.objects.lock().unwrap().paging_queues[&other.2].clone();
        let start = Instant::now();
        while !own.is_through() {
            assert!(start.elapsed() < Duration::from_secs(20));
        }
        drop(own);
        guest.standin.hold_paging(true);
        for value in 1..=2 {
            assert_eq!(map(&mut guest, one.2, one.3), value);
        }
        let (status, calls, waits) = give(&mut guest, &other.1, 1);
        assert_eq!((status, calls.len(), waits), (Status::SUCCESS, 1, 0), "{vendor:?}: {calls:?}");
        assert!(guest.standin.is_through(other.0), "{vendor:?}: the work is done meanwhile");
        assert_eq!(said(&guest)[..2], [1, 0]);

        // With a change on each, each waits for one.
        map(&mut guest, other.2, other.3);
        for (engine, work, ..) in [&one, &other] {
            let (status, calls, waits) = give(&mut guest, work, 1);
            assert_eq!((status, calls.len(), waits), (Status::SUCCESS, 2, 1), "{vendor:?}: {calls:?}");
            assert!(!guest.standin.is_through(*engine));
        }
        guest.standin.hold_paging(false);
        assert!(guest.standin.is_through(one.0) && guest.standin.is_through(other.0));
        guest.finish();
    }
}

/// Once for each program that gave the card work, with that program's own counts.
#[test]
fn the_line_at_a_programs_end_has_its_counts() {
    let log = log_of("the_line_at_a_programs_end_has_its_counts", || {
        let start = |process| {
            let mut guest = Guest::numbered(Vendor::Amd, process);
            let device = guest.device();
            let context = guest.context(device);
            let (allocation, paging) = (guest.allocation(device, SIZE), paging_queue(&mut guest, device).0);
            (guest, device, submit(context, &empty_work()), allocation, paging)
        };
        let (mut guest, device, work, allocation, paging) = start(0x40);
        let reclaim = Message::new(Command::ReclaimAllocations)
            .u32(0, device)
            .u32(4, paging)
            .u32(8, 1)
            .u32(12, 0)
            .u32(16, allocation);
        // Work and an answer with nothing pending.
        assert_eq!(guest.status(&work), Status::SUCCESS);
        assert_eq!(u64_at(&guest.ask(&reclaim), 0), Ok(0));
        guest.standin.hold_paging(true);
        for value in 1..=2 {
            map(&mut guest, paging, allocation);
            for _ in 0..2 {
                assert_eq!(guest.status(&work), Status::SUCCESS);
            }
            assert_eq!(u64_at(&guest.ask(&reclaim), 0), Ok(value));
        }
        assert_eq!(u64_at(&guest.ask(&reclaim), 0), Ok(2));
        // Windows says that it's done, with no value.
        guest.standin.fail_next(Call::MakeResident, Status::SUCCESS);
        let resident = guest.ask(&make_resident(device, paging, &[allocation]));
        assert_eq!((u64_at(&resident, 0), status_at(&resident, 16)), (Ok(0), Status::SUCCESS));
        assert_eq!(said(&guest), [5, 2, 3, 1]);
        guest.standin.hold_paging(false);

        let (mut second, _, work, ..) = start(0x80);
        assert_eq!(second.status(&work), Status::SUCCESS);
        let (idle, ..) = start(0xC0);
        for guest in [guest, second, idle] {
            guest.finish();
        }
    });
    let Some(log) = log else { return };
    let lines: Vec<&String> = log.iter().filter(|line| line.contains("it gave the card")).collect();
    let line = |program, work, early, ours, windows| {
        format!(
            "{program}: it gave the card {work} pieces of work, {early} of them while a change was pending that the \
             context had no wait for yet. Meanwhile {ours} answers of ours had the last value, and {windows} of \
             Windows' the value 0"
        )
    };
    assert_eq!(lines, [&line("0x40", 5, 2, 3, 1), &line("0x80", 1, 0, 0, 0)], "{log:?}");
}

/// The first five are told of, for each program, and the line at its end counts all.
#[test]
fn work_before_a_change_is_done_is_told_five_times() {
    const TIMES: usize = 8;
    let log = log_of("work_before_a_change_is_done_is_told_five_times", || {
        for process in [0x40, 0x80] {
            let mut guest = Guest::numbered(Vendor::Amd, process);
            let device = guest.device();
            let context = guest.context(device);
            let allocation = guest.allocation(device, SIZE);
            let paging = paging_queue(&mut guest, device).0;
            guest.standin.hold_paging(true);
            for _ in 0..TIMES {
                map(&mut guest, paging, allocation);
                assert_eq!(guest.status(&submit(context, &empty_work())), Status::SUCCESS);
            }
            guest.standin.hold_paging(false);
            guest.finish();
        }
    });
    let Some(log) = log else { return };
    for program in ["0x40", "0x80"] {
        let its = |what: &str| -> Vec<&String> {
            let start = format!("{program}: {what}");
            log.iter().filter(|line| line.starts_with(&start)).collect()
        };
        let expected: Vec<String> = (1..=5)
            .map(|value| {
                format!(
                    "{program}: work came while a change was pending, so its context gets a wait: a paging queue is \
                     at 0 of {value}. Its last answer was 0x103 with the value {value}, to MapGpuAddresses. By the \
                     guest it waits for 0"
                )
            })
            .collect();
        assert_eq!(its("work came while"), expected.iter().collect::<Vec<_>>());
        let end = its("it gave the card");
        assert!(end.len() == 1 && end[0].contains(" 8 pieces of work, 8 of them "), "{end:?}");
    }
}

/// The room for its wait isn't needed for that.
#[test]
fn work_on_a_slow_card_is_taken_if_there_is_room_for_the_work() {
    let mut guest = Guest::new(Vendor::Amd);
    let device = guest.device();
    let context = guest.context(device);
    let allocation = guest.allocation(device, SIZE);
    let paging = paging_queue(&mut guest, device).0;
    let work = submit(context, &empty_work());
    // For two pieces of work and no wait.
    leave(&guest, room_for(&work, 2) + EACH as u64 - 1);
    guest.standin.hold_work(true);
    assert_eq!(guest.status(&work), Status::SUCCESS);
    map(&mut guest, paging, allocation);
    let standin = Arc::clone(&guest.standin);
    let slow = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        standin.hold_work(false);
    });
    let status = guest.status(&work);
    slow.join().unwrap();
    assert_eq!((status, guest.standin.submitted().len()), (Status::SUCCESS, 2));
    guest.finish();
}
