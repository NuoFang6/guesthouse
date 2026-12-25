use std::os::windows::io::AsRawHandle;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64};

use super::*;
use crate::copier::wire::Made;

/// How a copier in this process behaves, with its two ends of the pipes.
type Behaves = fn(Box<dyn Read + Send>, Box<dyn Write + Send>, &Life);

/// What outlives one run of the guest's kernel.
#[derive(Default)]
struct Life {
    started: AtomicU32,
    /// So often it can't be started now.
    not_now: AtomicU32,
    /// So many milliseconds its start takes.
    start_takes: AtomicU64,
    states: Mutex<Vec<State>>,
    /// The last copy that the guest's kernel wanted.
    ordered: AtomicU64,
    /// Copies that somebody was told of as soon as the copier had them.
    begun: Mutex<Vec<(u64, Instant)>>,
}

struct Pretend(Behaves, Arc<Life>);
struct NoProcess;

impl Place for Pretend {
    type Process = NoProcess;

    fn start(&self) -> io::Result<(NoProcess, Pipes)> {
        thread::sleep(Duration::from_millis(self.1.start_takes.load(Ordering::SeqCst)));
        if self.1.not_now.load(Ordering::SeqCst) > 0 {
            self.1.not_now.fetch_sub(1, Ordering::SeqCst);
            return Err(ErrorKind::WouldBlock.into());
        }
        self.1.started.fetch_add(1, Ordering::SeqCst);
        let (input, to) = io::pipe()?;
        let (from, output) = io::pipe()?;
        let (behaves, life) = (self.0, Arc::clone(&self.1));
        thread::spawn(move || behaves(Box::new(input), Box::new(output), &life));
        Ok((NoProcess, (Box::new(to), Box::new(from))))
    }
}

impl Process for NoProcess {
    fn give_surface(&self, surface: BorrowedHandle<'_>) -> io::Result<u64> {
        Ok(surface.as_raw_handle().expose_provenance() as u64)
    }

    fn give_buffer(&self, section: BorrowedHandle<'_>) -> io::Result<u64> {
        self.give_surface(section)
    }
}

struct Kernels(Arc<Life>, Sender<Word>);

impl Asker for Kernels {
    fn buffer(&self, _section: BorrowedHandle<'_>, _bytes: u64) {}

    fn answer(&self, word: Word) {
        if let Word::Begun { number } = word {
            return self.0.begun.lock().unwrap().push((number, Instant::now()));
        }
        let _ = self.1.send(word);
    }
}

struct Guests(Arc<Life>);

impl Owner for Guests {
    fn now(&self, state: State) {
        self.0.states.lock().unwrap().push(state);
    }

    fn is_over(&self) -> bool {
        self.0.states.lock().unwrap().iter().any(|state| matches!(state, State::Ended { .. }))
    }
}

/// One run of the guest's kernel, and nothing else asks for copies. It goes before the host does.
struct Run(Caller, Host);

impl std::ops::Deref for Run {
    type Target = Caller;

    fn deref(&self) -> &Caller {
        &self.0
    }
}

fn one_more(host: &Host, life: &Arc<Life>) -> (Caller, Receiver<Word>) {
    let (say, heard) = mpsc::channel();
    (host.asker(Kernels(Arc::clone(life), say)), heard)
}

fn run(behaves: Behaves, life: &Arc<Life>) -> (Run, Receiver<Word>) {
    let host = Host::new(Pretend(behaves, Arc::clone(life)), Screen::Warp, Guests(Arc::clone(life))).unwrap();
    let (caller, heard) = one_more(&host, life);
    (Run(caller, host), heard)
}

fn order(number: u64, surface: u64) -> Order {
    let part = guesthouse_messages::queue::Rectangle { left: 0, top: 0, right: 4, bottom: 4 };
    Order { number, surface, size: (4, 4), part, pitch: None, within: 2000 }
}

/// Copies the first picture of that surface.
fn copied(host: &Caller, heard: &Receiver<Word>, number: u64) -> Word {
    host.open(number, section(0x1000).unwrap());
    host.copy(order(number, number));
    heard.recv_timeout(Duration::from_secs(10)).expect("an answer")
}

fn ready(output: &mut impl Write) {
    output.write_all(HELLO).unwrap();
    Word::Ready("no card".into()).send(output).unwrap();
}

fn works(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
    ready(&mut output);
    while let Ok(Some(word)) = Word::read(&mut input) {
        if let Word::Copy(Order { number, .. }) = word {
            let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
            Word::Copied { number, made }.send(&mut output).unwrap();
        }
    }
}

fn fails(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
    ready(&mut output);
    while let Ok(Some(word)) = Word::read(&mut input) {
        if let Word::Copy(Order { number, .. }) = word {
            let why = "the card was lost".into();
            Word::NotCopied { number, kind: NotMade::Failed, why }.send(&mut output).unwrap();
        }
    }
}

/// Says that each copy is made as soon as there must be an order for it, and leaves the pipe full.
fn never_reads(input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, life: &Life) {
    ready(&mut output);
    let mut said = 0;
    loop {
        thread::sleep(Duration::from_millis(1));
        let number = life.ordered.load(Ordering::SeqCst);
        if number == said {
            continue;
        }
        thread::sleep(Duration::from_millis(20));
        let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
        if (Word::Copied { number, made }).send(&mut output).is_err() {
            break;
        }
        said = number;
    }
    drop(input);
}

#[test]
fn one_that_failed_is_the_last_in_the_vmms_life() {
    let life = Arc::new(Life::default());
    let (host, heard) = run(fails, &life);
    let Word::NotCopied { kind: NotMade::Failed, why, .. } = copied(&host, &heard, 1) else { panic!() };
    assert_eq!(why, "the card was lost");
    let ended = State::Ended { why, at_work: true };
    assert_eq!(life.states.lock().unwrap().last(), Some(&ended));

    // The guest starts again.
    drop(host);
    let (host, heard) = run(works, &life);
    host.prepare();
    let Word::NotCopied { kind: NotMade::Failed, why, .. } = copied(&host, &heard, 1) else { panic!() };
    assert!(why.contains("until the VMM is started again"), "{why}");
    drop(host);
    assert_eq!(life.started.load(Ordering::SeqCst), 1);
    assert_eq!(life.states.lock().unwrap().len(), 2, "started and ended");
}

/// As when the starter says that it can't be now.
#[test]
fn one_that_cant_be_started_now_may_be_the_next_time() {
    let life = Arc::new(Life::default());
    life.not_now.store(3, Ordering::SeqCst);
    let (host, heard) = run(works, &life);
    host.prepare();
    // The first order may come during the start that was asked for before it, and shares that one's answer then.
    let made = (1..=4).find(|&number| match copied(&host, &heard, number) {
        Word::Copied { .. } => true,
        Word::NotCopied { kind: NotMade::NotYet, .. } => false,
        word => panic!("{word:?}"),
    });
    assert!(matches!(made, Some(3 | 4)), "{made:?}");
    assert_eq!(life.not_now.load(Ordering::SeqCst), 0);
    assert_eq!(host.to_do(), 0);
    drop(host);
    assert_eq!(life.started.load(Ordering::SeqCst), 1);
    assert_eq!(life.states.lock().unwrap().len(), 1, "it was started, and never ended for good");
}

/// The guest's kernel waits 2 seconds, and makes no copies any more if it has heard nothing by then.
#[test]
fn a_start_that_takes_long_keeps_nobody_waiting() {
    let life = Arc::new(Life::default());
    life.start_takes.store(3000, Ordering::SeqCst);
    let (host, heard) = run(works, &life);
    host.prepare();
    // The second one's time is up at about the end of the start, so it may go either way.
    for number in 1..=2 {
        let begun = Instant::now();
        let word = copied(&host, &heard, number);
        let took = begun.elapsed();
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert!(matches!(word, Word::NotCopied { kind: NotMade::NotYet, .. }) || number == 2, "{word:?}");
    }
    thread::sleep(Duration::from_millis(1500));
    assert!(matches!(copied(&host, &heard, 3), Word::Copied { .. }));
    drop(host);
    assert_eq!(life.started.load(Ordering::SeqCst), 1);
}

#[test]
fn one_that_still_starts_is_gone_when_the_guests_kernel_is() {
    fn stays(mut input: Box<dyn Read + Send>, _output: Box<dyn Write + Send>, life: &Life) {
        while let Ok(Some(_)) = Word::read(&mut input) {}
        life.ordered.store(1, Ordering::SeqCst);
    }
    let life = Arc::new(Life::default());
    life.start_takes.store(500, Ordering::SeqCst);
    let (host, _heard) = run(stays, &life);
    host.prepare();
    // Its start has to be under way.
    thread::sleep(Duration::from_millis(100));
    drop(host);
    assert_eq!(life.started.load(Ordering::SeqCst), 1);
    let until = Instant::now() + Duration::from_secs(5);
    while life.ordered.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < until, "its pipe is still open");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(life.states.lock().unwrap().len(), 0, "nothing went wrong");
}

#[test]
fn a_surface_that_goes_while_the_copier_starts_is_no_failure() {
    fn starts_late(input: Box<dyn Read + Send>, output: Box<dyn Write + Send>, life: &Life) {
        thread::sleep(Duration::from_millis(200));
        works(input, output, life);
    }
    let life = Arc::new(Life::default());
    let (host, heard) = run(starts_late, &life);
    host.open(1, section(0x1000).unwrap());
    host.copy(order(1, 1));
    host.forget(1);
    let word = heard.recv_timeout(Duration::from_secs(10)).expect("an answer");
    assert!(matches!(word, Word::NotCopied { kind: NotMade::Refused, .. }), "{word:?}");
    assert!(matches!(copied(&host, &heard, 2), Word::Copied { .. }));
}

/// As where the card is at other work first, which Windows ends after 2 seconds.
#[test]
fn a_copy_that_the_card_gets_to_late_is_made_and_so_is_the_next() {
    fn late_once(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
        ready(&mut output);
        let mut takes = Duration::from_secs(3);
        while let Ok(Some(word)) = Word::read(&mut input) {
            if let Word::Copy(Order { number, .. }) = word {
                thread::sleep(std::mem::take(&mut takes));
                let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
                // Whoever has given it up doesn't listen any more.
                let _ = Word::Copied { number, made }.send(&mut output);
            }
        }
    }
    let life = Arc::new(Life::default());
    let (host, heard) = run(late_once, &life);
    for number in 1..=2 {
        let word = copied(&host, &heard, number);
        assert!(matches!(word, Word::Copied { number: its, .. } if its == number), "{word:?}");
    }
    drop(host);
    assert_eq!(life.started.load(Ordering::SeqCst), 1);
    assert_eq!(life.states.lock().unwrap().len(), 1, "it was started, and never ended for good");
}

/// However soon the guest starts again, a copy that never ends is the last one.
#[test]
fn a_copy_that_hangs_counts_also_if_the_guest_starts_again() {
    fn hangs(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
        ready(&mut output);
        while let Ok(Some(_)) = Word::read(&mut input) {}
    }
    let life = Arc::new(Life::default());
    for _ in 0..3 {
        let (host, _heard) = run(hangs, &life);
        host.open(1, section(0x1000).unwrap());
        host.copy(order(1, 1));
        thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(life.started.load(Ordering::SeqCst), 1);
    let ended = State::Ended { why: "a copy doesn't end".into(), at_work: true };
    assert_eq!(life.states.lock().unwrap()[1..], [ended]);
}

#[test]
fn what_is_forgotten_during_a_copy_is_closed_after_it() {
    static OPEN: AtomicU32 = AtomicU32::new(0);
    fn slow(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
        ready(&mut output);
        while let Ok(Some(word)) = Word::read(&mut input) {
            match word {
                Word::Open { .. } => _ = OPEN.fetch_add(1, Ordering::SeqCst),
                Word::Forget { .. } => _ = OPEN.fetch_sub(1, Ordering::SeqCst),
                Word::Copy(Order { number, .. }) => {
                    thread::sleep(Duration::from_millis(30));
                    let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
                    Word::Copied { number, made }.send(&mut output).unwrap();
                }
                _ => {}
            }
        }
    }
    let life = Arc::new(Life::default());
    let (host, heard) = run(slow, &life);
    // A surface that goes before the process has started gets no copy.
    host.prepare();
    let until = Instant::now() + Duration::from_secs(10);
    while life.states.lock().unwrap().is_empty() {
        assert!(Instant::now() < until, "it does not start");
        thread::sleep(Duration::from_millis(5));
    }
    for number in 1..=20 {
        host.open(number, section(0x1000).unwrap());
        host.copy(order(number, number));
        thread::sleep(Duration::from_millis(10));
        host.forget(number);
        let word = heard.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(word, Word::Copied { .. }), "{word:?}");
    }
    let until = Instant::now() + Duration::from_secs(10);
    while OPEN.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < until, "{} are still open", OPEN.load(Ordering::SeqCst));
        thread::sleep(Duration::from_millis(5));
    }
}

/// The others go on, and so does it with those that it had before.
#[test]
fn a_program_with_too_many_surfaces_gets_no_copy_of_those() {
    let life = Arc::new(Life::default());
    let (host, heard) = run(works, &life);
    let (other, others) = one_more(&host.1, &life);
    let last = MOST_SURFACES as u64;
    for number in 1..=last {
        assert!(matches!(copied(&host, &heard, number), Word::Copied { .. }), "{number}");
    }
    let word = copied(&host, &heard, last + 1);
    assert!(matches!(word, Word::NotCopied { kind: NotMade::Refused, .. }), "{word:?}");
    assert!(matches!(copied(&other, &others, 1), Word::Copied { .. }));
    host.copy(order(last + 2, last));
    assert!(matches!(heard.recv_timeout(Duration::from_secs(10)), Ok(Word::Copied { .. })));
    assert_eq!(life.states.lock().unwrap().len(), 1, "started, and not ended");
}

/// So the desktop's program gets its copies also if it starts late.
#[test]
fn only_programs_that_have_surfaces_or_a_buffer_take_places() {
    let life = Arc::new(Life::default());
    let (host, heard) = run(works, &life);
    let mut others: Vec<_> = (0..MOST_ASKERS).map(|_| one_more(&host.1, &life)).collect();
    others.iter().for_each(|(caller, _)| caller.prepare());
    assert!(matches!(copied(&host, &heard, 1), Word::Copied { .. }));
    // Its buffer stays, and so does its place.
    host.forget(1);
    let (last, lasts) = others.pop().unwrap();
    for (caller, heard) in &others {
        assert!(matches!(copied(caller, heard, 1), Word::Copied { .. }));
    }
    let word = copied(&last, &lasts, 1);
    assert!(matches!(word, Word::NotCopied { kind: NotMade::Refused, .. }), "{word:?}");
    assert!(matches!(copied(&host, &heard, 2), Word::Copied { .. }));
    // One that leaves takes its buffer along.
    drop(others.pop());
    assert!(matches!(copied(&last, &lasts, 2), Word::Copied { .. }));
}

/// The copier hears no number twice, though each program counts from one.
#[test]
fn two_programs_have_their_pictures_in_buffers_of_their_own() {
    static HEARD: Mutex<Vec<Word>> = Mutex::new(Vec::new());
    fn writes_down(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
        ready(&mut output);
        while let Ok(Some(word)) = Word::read(&mut input) {
            HEARD.lock().unwrap().push(word.clone());
            if let Word::Copy(Order { number, .. }) = word {
                let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
                Word::Copied { number, made }.send(&mut output).unwrap();
            }
        }
    }
    let life = Arc::new(Life::default());
    let (host, heard) = run(writes_down, &life);
    let (other, others) = one_more(&host.1, &life);
    let of_one = Order { number: 1, surface: 1, ..order(1, 1) };
    for (caller, heard) in [(&*host, &heard), (&other, &others)] {
        assert!(matches!(copied(caller, heard, 1), Word::Copied { number: 1, .. }));
    }
    other.copy(of_one);
    assert!(matches!(others.recv_timeout(Duration::from_secs(10)), Ok(Word::Copied { number: 1, .. })));
    // The other one's surface goes with it.
    drop(other);
    assert!(matches!(copied(&host, &heard, 2), Word::Copied { number: 2, .. }));
    let words = HEARD.lock().unwrap();
    let count = |is: fn(&Word) -> bool| words.iter().filter(|word| is(word)).count();
    assert_eq!(count(|word| matches!(word, Word::Buffer { .. })), 3, "{words:?}");
    assert_eq!(count(|word| matches!(word, Word::Forget { .. })), 1);
    let numbers: BTreeSet<u64> = words
        .iter()
        .filter_map(|word| match word {
            Word::Open { surface, .. } => Some(*surface),
            Word::Copy(order) => Some(order.number),
            _ => None,
        })
        .collect();
    assert_eq!(numbers.len(), 3 + 4, "{words:?}");
}

/// A guest chooses its screen's size, and its programs say it here. What isn't a part of such a surface, or has other
/// rows, is refused before the copier gets the surface or a buffer for it.
#[test]
fn each_size_of_a_screen_is_checked_before_the_copier_hears_of_it() {
    static HEARD: Mutex<Vec<Word>> = Mutex::new(Vec::new());
    fn writes_down(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
        ready(&mut output);
        while let Ok(Some(word)) = Word::read(&mut input) {
            HEARD.lock().unwrap().push(word.clone());
            if let Word::Copy(Order { number, .. }) = word {
                let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
                Word::Copied { number, made }.send(&mut output).unwrap();
            }
        }
    }
    let heard = || std::mem::take(&mut *HEARD.lock().unwrap());
    let life = Arc::new(Life::default());
    let (host, answers) = run(writes_down, &life);
    let answer = |order| {
        host.copy(order);
        answers.recv_timeout(Duration::from_secs(10)).expect("an answer")
    };
    assert!(matches!(copied(&host, &answers, 1), Word::Copied { .. }));
    heard();
    let sizes = [(800, 600), (1366, 768), (1920, 1080), (2560, 1440), (3840, 2160), (7680, 4320)];
    for (surface, (width, height)) in (2..).zip(sizes) {
        let pitch = u32::next_multiple_of(width * 4, 256);
        let part = |right: u32, bottom: u32| {
            let (right, bottom) = (right as i32, bottom as i32);
            guesthouse_messages::queue::Rectangle { left: 0, top: 0, right, bottom }
        };
        let right = Order { size: (width, height), part: part(width, height), ..order(surface, surface) };
        host.open(surface, section(0x1000).unwrap());
        for wrong in [
            Order { part: part(width + 1, height), ..right },
            Order { part: part(width, height + 1), ..right },
            Order { part: part(0, height), ..right },
            Order { pitch: Some(pitch - 256), ..right },
            Order { pitch: Some(pitch + 4), ..right },
            // Larger than any screen may be.
            Order { size: (7680, 4321), part: part(7680, 4321), ..right },
            Order { size: (7681, 4320), pitch: Some(30976), ..right },
        ] {
            let word = answer(wrong);
            assert!(matches!(word, Word::NotCopied { kind: NotMade::Refused, .. }), "{wrong:?}: {word:?}");
        }
        assert_eq!(heard(), [], "of {width}x{height}");
        for pitch in [None, Some(pitch)] {
            assert!(matches!(answer(Order { pitch, ..right }), Word::Copied { .. }), "{width}x{height}");
        }
        let there = heard().into_iter().find_map(|word| match word {
            Word::Buffer { bytes, .. } => Some(bytes),
            _ => None,
        });
        assert_eq!(there, Some(u64::from(width) * u64::from(height) * 4));
    }
}

/// The start isn't the copy's fault, so the copy has all of its time from when the copier gets it.
#[test]
fn a_slow_start_takes_nothing_from_the_first_copys_time() {
    fn slow(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
        ready(&mut output);
        while let Ok(Some(word)) = Word::read(&mut input) {
            if let Word::Copy(Order { number, .. }) = word {
                thread::sleep(Duration::from_millis(1000));
                let made = Made { format: 87, has_red_first: false, by_card: 1, by_processor: 1 };
                Word::Copied { number, made }.send(&mut output).unwrap();
            }
        }
    }
    let life = Arc::new(Life::default());
    life.start_takes.store(1200, Ordering::SeqCst);
    let (host, heard) = run(slow, &life);
    let asked = Instant::now();
    assert!(matches!(copied(&host, &heard, 1), Word::Copied { .. }));
    let ended = Instant::now();
    assert!(ended - asked >= Duration::from_millis(2200));
    let begun = life.begun.lock().unwrap();
    let [(1, begun)] = begun[..] else { panic!("{begun:?}") };
    assert!(begun - asked >= Duration::from_millis(1200), "{:?}", begun - asked);
    assert!(ended - begun < Duration::from_secs(2), "{:?}", ended - begun);
}

#[test]
fn a_model_is_passed_on_only_if_it_can_be_one() {
    fn models(mut input: Box<dyn Read + Send>, mut output: Box<dyn Write + Send>, _: &Life) {
        ready(&mut output);
        while let Ok(Some(word)) = Word::read(&mut input) {
            if let Word::Model(Model { number, size, .. }) = word {
                // Only zeros for the second.
                let data = vec![u8::from(size == (4, 4)); 100];
                Word::Modelled { number, data }.send(&mut output).unwrap();
            }
        }
    }
    let life = Arc::new(Life::default());
    let (host, heard) = run(models, &life);
    let asked = |model| {
        host.model(model);
        heard.recv_timeout(Duration::from_secs(10)).expect("an answer")
    };
    let good = Model { number: 7, size: (4, 4), pitch: Some(256) };
    assert_eq!(asked(good), Word::Modelled { number: 7, data: vec![1; 100] });
    let word = asked(Model { number: 8, pitch: Some(255), ..good });
    assert!(matches!(word, Word::NotCopied { number: 8, kind: NotMade::Refused, .. }), "{word:?}");
    let word = asked(Model { number: 9, size: (5, 4), ..good });
    assert!(matches!(word, Word::NotCopied { number: 9, kind: NotMade::Failed, .. }), "{word:?}");
}

/// The VMM's thread has to be free for the others that wait for it, whatever the copier does.
#[test]
fn one_that_never_reads_holds_nobody_up() {
    let life = Arc::new(Life::default());
    let (host, heard) = run(never_reads, &life);
    let begun = Instant::now();
    for number in 1..10_000 {
        // Its surface goes only once there is an answer to the first, which is when it has started.
        if number > 1 {
            host.forget(number - 1);
        }
        host.open(number, section(0x1000).unwrap());
        host.copy(order(number, number));
        // The host counts each surface and each order.
        life.ordered.store(2 * number, Ordering::SeqCst);
        if let Word::NotCopied { kind: NotMade::Failed, .. } =
            heard.recv_timeout(Duration::from_secs(10)).expect("an answer")
        {
            break;
        }
    }
    drop(host);
    assert!(begun.elapsed() < Duration::from_secs(20), "{:?}", begun.elapsed());
    let states = life.states.lock().unwrap();
    let Some(State::Ended { why, .. }) = states.last() else { panic!("{states:?}") };
    assert!(why.contains("doesn't listen"), "{why}");
}
