// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::os::windows::io::AsHandle;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use guesthouse_gpupv::link::Behind;
use guesthouse_messages::notice::Notice;

use super::super::channel::{Listener, Reply};
use super::super::shares::What;
use super::super::window::{MOST_OF_ONE, MOST_SHOWN};
use super::*;
use crate::devices::vmbus::{VmbusChannelHandle, VmbusChannelTransport};

const ONE: ProgramId = ProgramId(0x40);
const TWO: ProgramId = ProgramId(0x80);
const THREE: ProgramId = ProgramId(0xc0);
const START: u64 = 0x100_0000_0000;

fn window(bytes: u64) -> (Window, Arc<Mapped>) {
    window_with(bytes, Arc::default())
}

fn window_with(bytes: u64, log: Arc<Log>) -> (Window, Arc<Mapped>) {
    let mapped = Arc::new(Mapped::default());
    let window = Window::new(Arc::clone(&mapped) as _, BOUNDS, Arc::default(), log);
    assert!(window.place(START, bytes));
    (window, mapped)
}

#[test]
fn a_window_lies_in_its_bounds_and_stays_while_it_is_used() {
    let event = crate::os::new_notify_event().unwrap();
    let (window, mapped) = window(0x10_0000);
    let (start, end) = (BOUNDS.start, BOUNDS.end);
    for (at, bytes) in [
        (start - PAGE, 0x10_0000),
        (end - PAGE, 2 * PAGE),
        (start + 8, PAGE),
        (start, 8),
        (start, 0),
        (end, PAGE),
        (u64::MAX - PAGE + 1, PAGE),
        (0, u64::MAX),
    ] {
        assert!(!window.place(at, bytes), "{at:#x} {bytes:#x}");
    }
    let at = window.show(ONE, event.as_handle(), (0x7000, PAGE), true).unwrap();
    assert!(!window.place(START, 0x20_0000), "something is shown there");
    assert!(window.hide(ONE, at));
    assert!(window.place(end - PAGE, PAGE));
    assert_eq!(mapped.count(), 0);
}

/// The next place may lie over a part of the last, and what others have stays theirs.
#[test]
fn a_window_moves_by_less_than_its_size_but_never_over_others() {
    const GIB: u64 = 1 << 30;
    const SCREEN: u64 = 128 << 20;
    let event = crate::os::new_notify_event().unwrap();
    let show = |window: &Window| window.show(ONE, event.as_handle(), (0x1000, PAGE), true);
    let (window, mapped) = window(8 * GIB);
    for by in [PAGE, 4 * GIB, 0, 8 * GIB - PAGE] {
        assert!(window.place(START + by, 8 * GIB));
        assert_eq!(*mapped.kept.lock().unwrap(), [(START + by, START + by + 8 * GIB)]);
        let at = show(&window).unwrap();
        assert_eq!(at, START + by);
        assert!(window.hide(ONE, at));
    }

    assert!(window.place(START, 8 * GIB));
    let screen = mapped.keep(START + 8 * GIB, SCREEN).unwrap();
    assert!(!window.place(START + PAGE, 8 * GIB));
    assert_eq!((show(&window), mapped.kept.lock().unwrap().len()), (None, 1), "the guest sees no window");
    assert!(window.place(START, 8 * GIB) && show(&window) == Some(START));
    assert!(window.hide(ONE, START));
    drop(screen);
    assert!(window.place(START + PAGE, 8 * GIB));
    drop(window);
    assert_eq!(*mapped.kept.lock().unwrap(), []);
}

#[test]
fn a_window_stays_where_something_may_still_be() {
    let event = crate::os::new_notify_event().unwrap();
    let (window, mapped) = window(0x10_0000);
    let kept = || mapped.kept.lock().unwrap().clone();
    let show = || window.show(ONE, event.as_handle(), (0x1000, PAGE), true).unwrap();
    let at = show();
    mapped.stuck.store(true, Ordering::Relaxed);
    assert!(!window.hide(ONE, at));
    assert!(!window.place(START + PAGE, 0x10_0000));
    assert_eq!(kept(), [(START, START + 0x10_0000)]);
    // The same if the guest's kernel is gone.
    assert!(!window.lose(ONE) && window.give_up_lost());
    assert_eq!(kept(), [(START, START + 0x10_0000)]);
    mapped.stuck.store(false, Ordering::Relaxed);
    assert!(window.hide_all_of(ONE));
    assert_eq!(kept(), [], "the room went with the last piece");

    // The next kernel says the same while the last one's programs are on their way out, and has it from then on.
    assert!(window.place(START, 0x10_0000));
    let at = show();
    assert!(window.give_up_lost() && window.place(START, 0x10_0000));
    assert!(window.hide(ONE, at));
    assert_eq!((kept(), show()), (vec![(START, START + 0x10_0000)], START));
}

/// The guest picks the place, so its VM goes on whatever that is.
#[test]
fn a_guest_that_wants_a_place_of_its_screen_for_the_card_goes_on() {
    let guest = Guest::new(Vendor::Amd);
    guest.card.channels.iter().for_each(|channel| channel.on_close());
    guest.is_at_rest();
    assert_eq!(*guest.mapped.kept.lock().unwrap(), []);
    let screen = guest.mapped.keep(PLACE.0 + PLACE.1 / 2, PAGE).unwrap();
    let [global, vgpu] = &guest.card.channels;
    global.on_open(guest.global.handle(), &[0; 120]).unwrap();
    vgpu.on_open(guest.vgpu.handle(), &[0; 120]).unwrap();
    let place = Message::new(Command::SetIoSpace).u64(0, PLACE.0).u64(8, PLACE.1);
    assert_eq!(guest.status(0, &place), Status::INVALID_PARAMETER);
    // A program finds no memory where the guest could read its fence.
    let one = guest.program();
    let device = guest.device(one);
    let fence = guest.ask(one, &create_fence(device));
    assert_eq!(u32_at(&fence, 0), Ok(0));
    drop(screen);
    assert_eq!(guest.status(0, &place), Status::SUCCESS);
    guest.fence(one, device);
    guest.end(one);
    guest.is_at_rest();
}

/// Its message may have been read before the kernel went, and be looked at only after.
#[test]
fn a_kernel_that_is_gone_takes_no_place() {
    let guest = Guest::new(Vendor::Amd);
    let programs = &guest.card.programs;
    let kept = || guest.mapped.kept.lock().unwrap().clone();
    let place = |by: u64| Message::new(Command::SetIoSpace).u64(0, PLACE.0 + by).u64(8, PLACE.1).to(0);
    programs.message(place(PAGE), programs.reply_to_the_kernel());
    assert_eq!(kept(), [(PLACE.0 + PAGE, PLACE.0 + PAGE + PLACE.1)]);
    let late = programs.reply_to_the_kernel();
    guest.card.channels.iter().for_each(|channel| channel.on_close());
    guest.is_at_rest();
    programs.message(place(0), late);
    assert_eq!(kept(), []);
    guest.open();
    assert_eq!(kept(), [(PLACE.0, PLACE.0 + PLACE.1)]);
    guest.is_at_rest();
}

/// Has the messages, and leaves them for later.
#[derive(Default)]
struct Slow(Mutex<Vec<Reply>>);

impl Listener for Slow {
    fn message(&self, _bytes: Vec<u8>, reply: Reply) {
        self.0.lock().unwrap().push(reply);
    }

    fn closed(&self) {}
}

#[test]
fn a_channel_stays_open_for_what_counts_only_while_it_is() {
    let (line, slow) = (Arc::new(Line::default()), Arc::new(Slow::default()));
    let device = CardChannel::new(Role::Global, Arc::clone(&line), Arc::clone(&slow) as _);
    device.start().unwrap();
    let channel = InMemoryVmbusChannel::new(1, 1 << 20);
    let open = || device.on_open(channel.handle(), &[0; 120]).unwrap();
    let next = || {
        let kind = VmbusPacketKind::Inband;
        channel.push_from_guest(VmbusPacket {
            kind,
            flags: 0,
            transaction_id: 0,
            ranges: Vec::new(),
            payload: vec![0; 8],
        });
        device.on_notify(&channel.handle());
        let until = Instant::now() + PATIENCE;
        loop {
            if let Some(reply) = slow.0.lock().unwrap().pop() {
                return reply;
            }
            assert!(Instant::now() < until, "nothing came");
            thread::sleep(Duration::from_millis(1));
        }
    };
    open();
    let first = next();
    assert_eq!(first.while_open(&line, || 5), Some(5));
    assert_eq!(first.while_open(&Arc::default(), || 5), None, "that's another channel");
    let is_closed = AtomicBool::new(false);
    thread::scope(|scope| {
        let meanwhile = || {
            scope.spawn(|| {
                device.on_close();
                is_closed.store(true, Ordering::Relaxed);
            });
            thread::sleep(Duration::from_millis(50));
            is_closed.load(Ordering::Relaxed)
        };
        assert_eq!(first.while_open(&line, meanwhile), Some(false));
    });
    assert_eq!(first.while_open(&line, || 5), None);
    open();
    assert_eq!(first.while_open(&line, || 5), None, "that's the next kernel's");
    assert_eq!(next().while_open(&line, || 5), Some(5));
}

#[test]
fn memory_gets_a_place_that_large_pages_fit_and_no_two_get_the_same() {
    let event = crate::os::new_notify_event().unwrap();
    let show = |window: &Window, program, place| window.show(program, event.as_handle(), place, false);
    let (window, mapped) = window(0x100_0000);
    for wrong in [(0, PAGE), (0x1008, PAGE), (0x1000, 0), (0x1000, 12), (u64::MAX - PAGE + 1, 2 * PAGE)] {
        assert_eq!(show(&window, ONE, wrong), None);
    }
    let page = show(&window, ONE, (0x5000, PAGE)).unwrap();
    let block = show(&window, TWO, (0x3_4000, 0x2_0000)).unwrap();
    let large = show(&window, ONE, (0x7FF_0021_3000, 0x40_0000)).unwrap();
    assert_eq!((page, block % 0x1_0000, large % 0x20_0000), (START, 0x4000, 0x1_3000));
    assert!(page + PAGE <= block && block + 0x2_0000 <= large);
    assert_eq!(show(&window, ONE, (0x1000, 0x100_0000)), None, "there is no room for so much");

    // Only who shows it may hide it.
    assert!(window.hide(TWO, large) && window.hide(ONE, large + PAGE));
    assert_eq!(mapped.count(), 3);
    assert!(window.hide_all_of(ONE));
    assert_eq!((mapped.count(), window.shown()), (1, (1, 0)));
    assert!(window.hide(TWO, block));
    // All of it is one run again.
    assert_eq!(show(&window, ONE, (0x1_0000_0000, 0x100_0000)), Some(START));
}

/// Whoever has them, and also if their memory is gone. One that is taken out makes room for the next.
#[test]
fn only_so_many_pieces_are_shown_at_a_time() {
    let (event, log) = (crate::os::new_notify_event().unwrap(), Arc::new(Log::default()));
    let (window, mapped) = window_with(2 * MOST_SHOWN as u64 * PAGE, Arc::clone(&log));
    let show = |program| window.show(program, event.as_handle(), (0x1000, PAGE), true);
    let first = show(ONE).unwrap();
    assert!((1..MOST_OF_ONE).all(|_| show(ONE).is_some()));
    let said = log.wanted();
    assert_eq!(show(ONE), None, "the rest is for others");
    assert!((MOST_OF_ONE..MOST_SHOWN).all(|_| show(TWO).is_some()));
    assert_eq!([ONE, TWO, THREE].map(show), [None; 3]);
    assert_eq!(mapped.count(), MOST_SHOWN);
    assert_eq!(log.wanted(), said + 2, "once that there can be no more, and that there are twice as many");
    assert!(window.hide(ONE, first));
    assert_eq!([THREE, THREE, ONE].map(show), [Some(first), None, None]);
    assert!(window.lose(ONE));
    assert_eq!(window.shown(), (MOST_OF_ONE + 1, MOST_OF_ONE - 1));
    assert_eq!(show(THREE), None);
    assert!(window.hide_all_of(ONE));
    assert!((0..MOST_OF_ONE - 1).all(|_| show(ONE).is_some()));
    assert_eq!(show(ONE), None);
    assert!(window.close());
    assert_eq!(mapped.count(), 0);
}

/// Its program in the guest may still use the place, and doesn't know yet that the process is gone.
#[test]
fn a_place_that_lost_its_memory_is_nobody_elses_until_the_guest_gives_it_up() {
    const BLOCK: u64 = 0x1_0000;
    let event = crate::os::new_notify_event().unwrap();
    let kept = Arc::new(AtomicU64::new(0));
    let mapped = Arc::new(Mapped::default());
    let window = Window::new(Arc::clone(&mapped) as _, BOUNDS, Arc::clone(&kept), Arc::default());
    assert!(window.place(START, 0x10_0000));
    let show = |program, place| window.show(program, event.as_handle(), place, true);
    let (small, large) = (show(ONE, (0x1000, PAGE)).unwrap(), show(ONE, (0x5_3000, 0x4_2000)).unwrap());
    let theirs = show(TWO, (0x1000, PAGE)).unwrap();
    let nothing_there = [theirs, large + 0x4_2000, START - 1, 0, u64::MAX];
    assert!(
        ![small, large].iter().chain(&nothing_there).any(|&at| window.fill_in(at)),
        "nobody has lost anything"
    );

    assert!(window.lose(ONE));
    assert_eq!((mapped.count(), window.shown()), (1, (1, 2)));
    let others = show(TWO, (0x5_3000, 0x4_2000)).unwrap();
    assert!(others + 0x4_2000 <= large || others >= large + 0x4_2000);
    assert!(window.hide(TWO, others));

    // It looks at the last bytes of the first block, twice, and at the first ones of the next.
    let next = large - large % BLOCK + BLOCK;
    assert!([next - 1, next - 8, next, small + 8].iter().all(|&at| window.fill_in(at)));
    assert!(!nothing_there.iter().any(|&at| window.fill_in(at)));
    assert_eq!((mapped.count(), kept.load(Ordering::Relaxed)), (4, BLOCK), "one block for all");
    assert_eq!([small, large, next].map(|at| mapped.read(at)), [0; 3]);
    assert!(window.lose(ONE));
    assert_eq!(mapped.count(), 4, "there is nothing more to lose");

    mapped.stuck.store(true, Ordering::Relaxed);
    assert!(!window.hide_all_of(ONE) && !window.give_up_lost());
    assert_eq!((kept.load(Ordering::Relaxed), window.shown()), (BLOCK, (1, 2)));
    mapped.stuck.store(false, Ordering::Relaxed);
    assert!(window.give_up_lost());
    assert_eq!((mapped.count(), window.shown(), kept.load(Ordering::Relaxed)), (1, (1, 0), 0));
    // The guest's next kernel has the same room.
    assert!(window.place(START, 0x10_0000));
    assert!(!window.fill_in(large) && window.hide(TWO, theirs));
    assert_eq!(show(TWO, (0x1_0000_0000, 0x10_0000)), Some(START), "all of it is one run again");
}

#[test]
fn room_where_something_may_still_be_is_not_used_again() {
    let event = crate::os::new_notify_event().unwrap();
    let (window, mapped) = window(PAGE);
    let at = window.show(ONE, event.as_handle(), (0x1000, PAGE), true).unwrap();
    mapped.stuck.store(true, Ordering::Relaxed);
    assert!(!window.hide(ONE, at) && !window.hide_all_of(ONE));
    assert_eq!(window.show(TWO, event.as_handle(), (0x1000, PAGE), true), None);
    mapped.stuck.store(false, Ordering::Relaxed);
    assert!(window.hide_all_of(ONE));
    assert_eq!(window.show(TWO, event.as_handle(), (0x1000, PAGE), true), Some(at));
}

/// A channel whose ring the guest has spoiled.
struct Spoiled;

impl VmbusChannelTransport for Spoiled {
    fn channel_id(&self) -> u32 {
        1
    }

    fn connection_id(&self) -> u32 {
        1
    }

    fn open_id(&self) -> u32 {
        1
    }

    fn is_open(&self) -> bool {
        true
    }

    fn can_send(&self, _payload: usize) -> bool {
        false
    }

    fn send_packet(&self, _: VmbusPacketKind, _: u16, _: u64, _: &[u8]) -> Result<bool, VmmError> {
        Err(VmmError::NoResources)
    }

    fn try_recv_packet(&self) -> Result<Option<VmbusPacket>, VmmError> {
        Err(VmmError::NoResources)
    }

    fn notify_guest(&self) -> Result<(), VmmError> {
        Ok(())
    }

    fn set_host_interrupt_mask(&self, _masked: bool) {}
}

pub struct Nobody;

impl Listener for Nobody {
    fn message(&self, _bytes: Vec<u8>, _reply: Reply) {}

    fn closed(&self) {}
}

#[test]
fn the_log_tells_how_many_pieces_there_are_when_it_doubles() {
    let log = Arc::new(Log::default());
    let event = crate::os::new_notify_event().unwrap();
    let (window, _mapped) = window_with(0x10_0000, Arc::clone(&log));
    let show = |count: u64| {
        for at in 1..=count {
            window.show(ONE, event.as_handle(), (at * PAGE, PAGE), true).unwrap();
        }
        log.wanted()
    };
    assert_eq!([show(63), show(1), show(63), show(1)], [0, 1, 1, 2]);
    // Fewer, and then as many again.
    assert!(window.hide_all_of(ONE));
    assert_eq!([show(128), show(127), show(1)], [2, 2, 3]);
}

/// The log has room for so many lines and then for few more.
#[test]
fn what_a_guest_can_have_said_any_number_of_times_goes_through_the_log() {
    let log = Arc::new(Log::default());
    let event = crate::os::new_notify_event().unwrap();
    let (window, mapped) = window_with(0x10_0000, Arc::clone(&log));
    let show = |at| window.show(ONE, event.as_handle(), (at, PAGE), true);
    let places = [0x1000, 0x2000, 0x3000].map(|at| show(at).unwrap());
    assert_eq!(log.wanted(), 0);
    mapped.full.store(true, Ordering::Relaxed);
    assert_eq!((show(0x4000), log.wanted()), (None, 1));
    mapped.stuck.store(true, Ordering::Relaxed);
    assert_eq!((window.hide(ONE, places[0]), log.wanted()), (false, 2));
    assert_eq!((window.hide_all_of(ONE), log.wanted()), (false, 3), "one line for all pieces");
    mapped.stuck.store(false, Ordering::Relaxed);
    assert_eq!((window.hide_all_of(ONE), log.wanted()), (true, 3));

    let line = Arc::new(Line::new(Arc::clone(&log)));
    let channel = CardChannel::new(Role::Card, Arc::clone(&line), Arc::new(Nobody));
    // Also after it was opened once more.
    for lines in [4, 5] {
        channel.on_open(VmbusChannelHandle::from_transport(Arc::new(Spoiled)), &[0; 120]).unwrap();
        line.notice(Notice::WakeEvent { event: 1, release: 1 });
        assert_eq!(log.wanted(), lines);
    }
}

#[test]
fn what_is_shared_stays_as_long_as_anybody_uses_it() {
    let shares = Shares::default();
    let [first, second] = [(); 2].map(|()| shares.new_number(ONE).unwrap());
    assert_eq!((first, second), (0x0100_0000, 0x0100_0040));
    let [behind_it, behind_the_other] = [(1, 30), (2, 5)].map(|(resource, bytes)| Behind { resource, bytes });
    let what = What::anything();
    let handle = what.handle.as_raw_handle();
    shares.offered(ONE, first, what, behind_it, false, 35).unwrap();
    shares.offered(ONE, second, What::anything(), behind_the_other, true, 35).unwrap();
    let kept = shares.kept();
    let kept = || kept.load(Ordering::Relaxed);
    let is_there = |number| shares.asked(number).inspect(|_| shares.answered(number)).is_some();
    assert_eq!(shares.asked(first).unwrap().handle.as_raw_handle(), handle);
    shares.answered(first);

    shares.opened(TWO, first);
    shares.opened(TWO, first);
    shares.let_go(ONE, first);
    // It has let go of all that it had.
    shares.let_go(ONE, first);
    assert_eq!([ONE, TWO].map(|program| shares.opened_by(program)), [0, 30]);
    shares.let_go(TWO, first);
    assert!(is_there(first));
    assert_eq!(shares.opened_by(TWO), 30);
    // Only its maker can say that it has destroyed it, and only once.
    shares.unmade(TWO, 1);
    assert_eq!(kept(), 0);
    shares.unmade(ONE, 1);
    shares.unmade(ONE, 1);
    assert_eq!(kept(), 30);
    shares.gone(TWO);
    assert!(!is_there(first));
    assert_eq!((kept(), shares.opened_by(TWO)), (0, 0));

    // A name goes when the guest ends it, and who has it open keeps it.
    shares.gone(ONE);
    shares.opened(TWO, second);
    shares.end_name(second);
    assert!(is_there(second));
    assert_eq!(kept(), 5);
    shares.let_go(TWO, second);
    assert_eq!((shares.count(), kept()), (0, 0));
}

#[test]
fn numbers_of_shared_things_come_back_and_run_out() {
    let shares = Shares::default();
    // One program gets a quarter of them, and the others the rest.
    let all_for = |program| std::iter::from_fn(|| shares.new_number(program)).collect::<Vec<u32>>();
    let all: Vec<u32> = [ONE, TWO, ProgramId(3), ProgramId(4)].map(all_for).concat();
    assert_eq!((all[0x1_0000], all.len(), all.last()), (0x0140_0000, 0x4_0000, Some(&0x01FF_FFC0)));
    assert_eq!(shares.new_number(ProgramId(5)), None);
    shares.unused(ONE, all[5]);
    shares.unused(ONE, all[3]);
    assert_eq!([(); 3].map(|()| shares.new_number(ONE)), [Some(all[5]), Some(all[3]), None]);
    // One that is shared counts for its maker, also after that is gone.
    shares.offered(ONE, all[3], What::anything(), Behind { resource: 1, bytes: 9 }, true, 9).unwrap();
    shares.gone(ONE);
    assert_eq!(shares.new_number(ONE), None);
    shares.clear();
    assert_eq!((shares.count(), shares.new_number(ONE)), (0, Some(all[3])));
    assert_eq!(shares.kept().load(Ordering::Relaxed), 0);
}

/// After a few tries the place counts as lost, whatever the reason.
#[test]
fn a_place_that_processors_cant_use_gets_zeros_after_a_while() {
    const LARGE: u64 = 0x4_0000;
    let event = crate::os::new_notify_event().unwrap();
    let kept = Arc::new(AtomicU64::new(0));
    let mapped = Arc::new(Mapped::default());
    let window = Window::new(Arc::clone(&mapped) as _, BOUNDS, Arc::clone(&kept), Arc::default());
    assert!(window.place(START, 0x10_0000));
    let show = |program| window.show(program, event.as_handle(), (0x1_0000, LARGE), true).unwrap();
    let (one, two) = (show(ONE), show(TWO));
    let start = Instant::now();
    let after = |millis| start + Duration::from_millis(millis);
    let wait = |millis| Some(Duration::from_millis(millis));
    assert!([START - 1, two + LARGE, 0, u64::MAX].iter().all(|&at| window.replace(at, start).is_none()));

    // Two threads take turns at two pages, and neither has to begin anew.
    let mut now = 0;
    for millis in [2, 4, 8, 16, 32, 64] {
        assert_eq!([one + 8, two].map(|at| window.replace(at, after(now))), [wait(millis); 2]);
        now += millis;
    }
    // Many processors at once are soon through with their tries, but Windows may need its time.
    for _ in 0..20 {
        assert!(window.replace(one + PAGE, after(now)).is_some());
    }
    assert_eq!((mapped.count(), window.shown()), (2, (2, 0)));

    mapped.stuck.store(true, Ordering::Relaxed);
    assert_eq!(window.replace(one, after(now)), None);
    assert_eq!(window.shown(), (2, 0), "the memory may still be there");
    mapped.stuck.store(false, Ordering::Relaxed);
    assert_eq!(window.replace(one, after(now)), Some(Duration::ZERO));
    assert_eq!((mapped.count(), window.shown(), kept.load(Ordering::Relaxed)), (2, (1, 1), 0x1_0000));
    assert_eq!(mapped.read(one), 0);
    // From here on it's like any that was lost, also for a processor that comes late.
    assert!(window.fill_in(one + LARGE - 8));
    assert_eq!(window.replace(one + 0x1_0000, after(now)), Some(Duration::ZERO));
    assert_eq!((mapped.count(), window.shown()), (4, (1, 1)));
    assert!(window.lose(ONE) && window.hide_all_of(ONE));
    assert_eq!((mapped.count(), window.shown(), kept.load(Ordering::Relaxed)), (1, (1, 0), 0));

    // Windows was done with the other one, and what happens much later has nothing to do with it.
    assert_eq!(window.replace(two, after(now + 1000)), wait(2));
    // Nor has what is shown there next.
    assert!(window.hide(TWO, two));
    assert_eq!([show(ONE), show(TWO)], [one, two]);
    assert_eq!(window.replace(two, after(now + 1000)), wait(2));
    assert!(window.hide(ONE, one) && window.hide(TWO, two));
}
