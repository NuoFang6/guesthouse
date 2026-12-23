// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The lines on a made-up PC with a made-up clock, and the speaker once on the PC's own, in silence.

use super::*;
use crate::pace::RATE;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;

/// How often a device asks for samples or has some.
const PERIOD: Duration = Duration::from_millis(10);
const PERIOD_FRAMES: usize = RATE / 100;
/// The guest's card is asked for what is due at least this often.
const STEP: Duration = Duration::from_millis(5);
const STEP_FRAMES: usize = RATE / 200;
/// What the guest hears late at the most: a period, what is kept ready, and what [`Pace`] lets that grow to.
const MOST_LATE: usize = PERIOD_FRAMES + RATE / 10 + RATE / 50 + 2 * STEP_FRAMES;

#[derive(Default)]
struct Pc {
    /// The default device, if there is one.
    device: Option<u32>,
    opened: Vec<u32>,
    open_now: usize,
    /// Whether that one runs.
    is_running: bool,
    /// What was heard of each frame, on whichever device.
    heard: Vec<u32>,
}

struct FakeDevice(Rc<RefCell<Pc>>);

struct FakeStream(Rc<RefCell<Pc>>);

impl Device for FakeDevice {
    type Stream = FakeStream;

    fn open(&mut self) -> Result<FakeStream, String> {
        let mut pc = self.0.borrow_mut();
        let device = pc.device.ok_or("no device")?;
        pc.opened.push(device);
        pc.open_now += 1;
        pc.is_running = true;
        assert_eq!(pc.open_now, 1, "one stream at a time");
        Ok(FakeStream(Rc::clone(&self.0)))
    }
}

impl Stream for FakeStream {
    fn rest(&mut self) -> bool {
        self.0.borrow_mut().is_running = false;
        true
    }

    fn go_on(&mut self) -> Result<(), String> {
        let mut pc = self.0.borrow_mut();
        pc.is_running = pc.device.is_some();
        pc.device.map(|_| ()).ok_or("it is gone".into())
    }

    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> Result<(), String> {
        let mut pc = self.0.borrow_mut();
        assert!(pc.is_running);
        // A default device that is no more is still there. One that was unplugged isn't.
        if pc.device.is_none() {
            return Err("it is gone".into());
        }
        let mut samples = vec![0xff; PERIOD_FRAMES * FRAME_BYTES];
        with(&mut samples);
        let frames = samples.as_chunks::<FRAME_BYTES>().0.iter().map(|frame| u32::from_ne_bytes(*frame));
        pc.heard.extend(frames);
        Ok(())
    }
}

impl Drop for FakeStream {
    fn drop(&mut self) {
        let mut pc = self.0.borrow_mut();
        (pc.open_now, pc.is_running) = (pc.open_now - 1, false);
    }
}

/// A guest that plays numbered frames, and the line to a made-up speaker.
struct Room {
    line: Line<FakeDevice, Played>,
    pc: Rc<RefCell<Pc>>,
    ring: Arc<Ring>,
    signals: Arc<Signals>,
    now: Instant,
    next: Next,
    /// The number of the next frame. 0 is silence.
    frame: u32,
}

impl Room {
    fn new(device: Option<u32>) -> Self {
        let pc = Rc::new(RefCell::new(Pc { device, ..Pc::default() }));
        let signals = Arc::new(Signals::new(PLAYBACK_LINGERS).unwrap());
        let ring = Arc::new(Ring::new());
        let end = Played { ring: Arc::clone(&ring), pace: Pace::default() };
        let line = Line::new(FakeDevice(Rc::clone(&pc)), end, Arc::clone(&signals));
        Self { line, pc, ring, signals, now: Instant::now(), next: Next::Sleep, frame: 1 }
    }

    fn guest_plays(&mut self, frames: usize) {
        let samples: Vec<u8> = (self.frame..self.frame + frames as u32).flat_map(u32::to_ne_bytes).collect();
        self.frame += frames as u32;
        for packet in samples.chunks(LONGEST_PACKET - HEADER) {
            self.ring.write(packet);
            self.signals.is_used(self.now);
        }
    }

    /// Lets time go by. The line's thread is run when it would run.
    fn go_on(&mut self, time: Duration, is_playing: bool) {
        for step in 1..=time.as_millis() / STEP.as_millis() {
            self.now += STEP;
            if is_playing {
                self.guest_plays(STEP_FRAMES);
            }
            if step % (PERIOD.as_millis() / STEP.as_millis()) == 0 {
                self.next = self.line.step(self.now);
            }
        }
    }

    fn plug_in(&mut self, device: Option<u32>) {
        self.pc.borrow_mut().device = device;
        self.signals.has_new_device();
    }

    fn opened(&self) -> Vec<u32> {
        self.pc.borrow().opened.clone()
    }

    /// What was heard since the last call, without the silence.
    fn heard(&self) -> Vec<u32> {
        let heard = std::mem::take(&mut self.pc.borrow_mut().heard);
        heard.into_iter().filter(|frame| *frame != 0).collect()
    }

    /// How many frames ago the guest played what is heard now.
    fn delay(&self) -> usize {
        (self.frame - self.pc.borrow().heard.last().copied().unwrap()) as usize
    }
}

fn is_in_order(heard: &[u32]) -> bool {
    heard.windows(2).all(|pair| pair[0] < pair[1])
}

#[test]
fn a_speaker_runs_only_while_the_guest_plays_and_a_little_longer() {
    let mut room = Room::new(Some(1));
    room.go_on(Duration::from_secs(1), false);
    assert_eq!((room.opened(), &room.next), (vec![], &Next::Sleep));
    room.go_on(Duration::from_secs(1), true);
    assert!(room.delay() <= PERIOD_FRAMES + RATE / 50 + 2 * STEP_FRAMES, "{}", room.delay());
    let heard = room.heard();
    let missing = room.frame as usize - heard.len();
    assert!(heard.iter().copied().eq(1..=heard.len() as u32) && missing < MOST_LATE, "{missing} missing");
    // Again before it stops.
    room.go_on(PLAYBACK_LINGERS - Duration::from_millis(100), false);
    room.go_on(Duration::from_millis(100), true);
    assert_eq!((room.pc.borrow().is_running, &room.next), (true, &Next::Listen));
    room.go_on(PLAYBACK_LINGERS + PERIOD, false);
    assert_eq!((room.pc.borrow().is_running, &room.next), (false, &Next::Sleep));
    // The same stream goes on, unless it has lost its device.
    room.go_on(PERIOD, true);
    assert_eq!((room.pc.borrow().is_running, room.opened()), (true, vec![1]));
    room.go_on(PLAYBACK_LINGERS + PERIOD, false);
    room.pc.borrow_mut().device = None;
    room.go_on(PERIOD, true);
    assert_eq!((room.pc.borrow().open_now, &room.next), (0, &Next::Retry(TRY_AGAIN)));
}

#[test]
fn a_guest_that_starts_and_stops_quickly_adds_no_delay_and_opens_nothing_again() {
    let mut room = Room::new(Some(1));
    for round in 1..100 {
        room.go_on(Duration::from_millis(10 * (round % 7)), true);
        room.go_on(Duration::from_millis(10 * (round % 5)), false);
    }
    room.go_on(Duration::from_secs(1), true);
    assert_eq!(room.opened(), [1]);
    assert!(room.delay() < MOST_LATE, "{}", room.delay());
    assert!(is_in_order(&room.heard()));
}

#[test]
fn without_a_device_nothing_is_kept_and_one_that_comes_is_used_at_once() {
    let mut room = Room::new(None);
    room.go_on(Duration::from_secs(10), true);
    assert!(room.opened().is_empty() && matches!(room.next, Next::Retry(_)));
    let before = room.frame;
    room.plug_in(Some(2));
    room.go_on(Duration::from_millis(100), true);
    assert_eq!(room.opened(), [2]);
    let heard = room.heard();
    let oldest = before as usize - RATE / 10 - PERIOD_FRAMES - RATE / 50;
    assert!(heard[0] as usize >= oldest && is_in_order(&heard), "{} of {before}", heard[0]);

    // One that Windows says nothing of is found as well.
    let mut room = Room::new(None);
    room.go_on(Duration::from_secs(5), true);
    room.pc.borrow_mut().device = Some(3);
    room.go_on(TRY_AGAIN + PERIOD, true);
    assert_eq!(room.opened(), [3]);
}

#[test]
fn a_device_that_is_unplugged_or_no_longer_the_default_is_left_for_the_next_one() {
    let mut room = Room::new(Some(1));
    room.go_on(Duration::from_secs(1), true);
    // Unplugged. Windows names the next one a little later.
    room.plug_in(None);
    room.go_on(Duration::from_millis(200), true);
    assert_eq!(room.pc.borrow().open_now, 0);
    room.heard();
    room.plug_in(Some(2));
    room.go_on(Duration::from_millis(500), true);
    let heard = room.heard();
    assert!(is_in_order(&heard) && heard.len() > RATE / 4, "{}", heard.len());
    // Another default while the last one is still there.
    room.plug_in(Some(3));
    room.go_on(Duration::from_millis(500), true);
    assert_eq!(room.opened(), [1, 2, 3]);
    assert!(room.delay() < MOST_LATE, "{}", room.delay());
    assert!(is_in_order(&room.heard()));
}

#[test]
fn sound_from_before_a_slow_device_was_open_is_not_heard() {
    let mut room = Room::new(Some(1));
    // The audio service took two seconds, in which the guest went on.
    room.guest_plays(2 * RATE);
    room.now += Duration::from_secs(2);
    let before = room.frame;
    room.go_on(Duration::from_millis(500), true);
    let heard = room.heard();
    assert!(heard[0] >= before && is_in_order(&heard), "{} of {before}", heard[0]);
}

fn pipe(of: &str) -> (Arc<PacketPipe>, PacketPipe) {
    let name = PathBuf::from(format!(r"\\.\pipe\guesthouse-test-{of}-{}", std::process::id()));
    let served = Arc::new(PacketPipe::serve(&name).unwrap());
    let vmm = PacketPipe::connect(&name).unwrap();
    assert!(served.accept(Duration::ZERO).unwrap());
    (served, vmm)
}

/// A device that says when it is opened and then takes for ever.
struct StuckDevice(mpsc::Sender<()>, mpsc::Receiver<()>);

impl Device for StuckDevice {
    type Stream = FakeStream;

    fn open(&mut self) -> Result<FakeStream, String> {
        self.0.send(()).unwrap();
        let _ = self.1.recv();
        Err("the test is over".into())
    }
}

#[test]
fn a_stuck_audio_service_holds_up_neither_the_vmm_nor_the_end() {
    let (served, vmm) = pipe("stuck");
    let (opening, is_opening) = mpsc::channel();
    let (_let_go, stuck) = mpsc::channel();
    let ring = Arc::new(Ring::new());
    let speaker = Arc::new(Signals::new(PLAYBACK_LINGERS).unwrap());
    let end = Played { ring: Arc::clone(&ring), pace: Pace::default() };
    start("stuck", &speaker, move |_| StuckDevice(opening, stuck), end).unwrap();
    let serving = thread::spawn(move || serve(&served, &ring, &speaker, None));

    vmm.send(&[RECORD, 0, 0, 0]).unwrap();
    let opened = is_opening.recv_timeout(Duration::from_millis(100));
    assert!(opened.is_err(), "recording without a microphone opens nothing");
    let mut packet = [0; HEADER + 960];
    packet[0] = PLAY;
    assert!(vmm.send(&packet).unwrap());
    is_opening.recv_timeout(Duration::from_secs(5)).expect("it is opened");
    let started = Instant::now();
    for _ in 0..1000 {
        // Whatever finds no room at once is lost. It is read so fast that this is rare.
        let _ = vmm.send(&packet).unwrap();
        assert!(vmm.send(&[RECORD, 0, 0, 0]).is_ok() && vmm.send(&[9]).is_ok());
    }
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    drop(vmm);
    let until = Instant::now() + Duration::from_secs(5);
    while !serving.is_finished() {
        assert!(Instant::now() < until, "it still serves");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Hears frames that count up, a period at a time.
struct FakeMicrophone {
    opened: Arc<Mutex<u32>>,
    signals: Arc<Signals>,
}

struct Hearing(Arc<Signals>, u32);

impl Device for FakeMicrophone {
    type Stream = Hearing;

    fn open(&mut self) -> Result<Hearing, String> {
        *self.opened.lock().unwrap() += 1;
        self.signals.ready.set();
        Ok(Hearing(Arc::clone(&self.signals), 1))
    }
}

impl Stream for Hearing {
    fn rest(&mut self) -> bool {
        false
    }

    fn go_on(&mut self) -> Result<(), String> {
        unreachable!("it was closed")
    }

    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> Result<(), String> {
        let mut samples: Vec<u8> =
            (self.1..self.1 + PERIOD_FRAMES as u32).flat_map(u32::to_ne_bytes).collect();
        self.1 += PERIOD_FRAMES as u32;
        with(&mut samples);
        thread::sleep(PERIOD);
        self.0.ready.set();
        Ok(())
    }
}

#[test]
fn the_microphone_is_open_only_while_the_guest_records_and_only_where_there_is_one() {
    let (served, vmm) = pipe("microphone");
    let opened = Arc::new(Mutex::new(0));
    let microphone = Arc::new(Signals::new(MICROPHONE_LINGERS).unwrap());
    let count = Arc::clone(&opened);
    let device = move |signals| FakeMicrophone { opened: count, signals };
    let line = start("microphone", &microphone, device, Heard(Arc::clone(&served))).unwrap();
    let (ring, speaker) = (Ring::new(), Signals::new(PLAYBACK_LINGERS).unwrap());
    let mut packet = [0; LONGEST_PACKET];

    thread::scope(|scope| {
        let serving = scope.spawn(|| serve(&served, &ring, &speaker, Some(&microphone)));
        // Playing is no recording.
        vmm.send(&[PLAY, 0, 0, 0, 1, 2, 3, 4]).unwrap();
        assert_eq!(vmm.receive(&mut packet, Some(Duration::from_millis(100))).unwrap(), None);
        assert_eq!(*opened.lock().unwrap(), 0);

        vmm.send(&[RECORD, 0, 0, 0]).unwrap();
        let mut last = 0;
        for _ in 0..10 {
            let size = vmm.receive(&mut packet, Some(Duration::from_secs(5))).unwrap().unwrap();
            assert_eq!(size, PERIOD_FRAMES * FRAME_BYTES);
            for frame in packet[..size].as_chunks::<FRAME_BYTES>().0 {
                last += 1;
                assert_eq!(u32::from_ne_bytes(*frame), last);
            }
        }
        // It isn't asked for again, so it is let go, and then nothing comes.
        thread::sleep(MICROPHONE_LINGERS * 2);
        while vmm.receive(&mut packet, Some(Duration::ZERO)).unwrap().is_some() {}
        assert_eq!(vmm.receive(&mut packet, Some(Duration::from_millis(100))).unwrap(), None);
        assert_eq!(*opened.lock().unwrap(), 1);
        drop(vmm);
        serving.join().unwrap();
    });
    microphone.end();
    line.join().unwrap();
}

#[test]
fn a_microphone_is_given_only_where_it_is_asked_for() {
    let parse = |args: &[&str]| parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
    let plain = parse(&["--sock", r"\\.\pipe\x", "--name", "Work"]).unwrap();
    assert_eq!(plain, Arguments { pipe: r"\\.\pipe\x".into(), name: "Work".into(), has_microphone: false });
    assert!(parse(&["--sock", r"\\.\pipe\x", "--capture", "1"]).unwrap().has_microphone);
    for wrong in
        [&["--capture", "1"][..], &["--sock"], &["--sock", "x", "--capture", "yes"], &["--loud", "1"]]
    {
        assert!(parse(wrong).is_err(), "{wrong:?}");
    }
}

/// How many frames the device has taken, beside what the real one does.
struct Counted<S>(S, Arc<Mutex<Vec<(Instant, usize)>>>);

impl Device for Counted<Speaker> {
    type Stream = Counted<<Speaker as Device>::Stream>;

    fn open(&mut self) -> Result<Self::Stream, String> {
        let started = Instant::now();
        // The first time also loads what the second finds loaded.
        drop(self.0.open()?);
        let (first, started) = (started.elapsed(), Instant::now());
        let mut stream = self.0.open()?;
        let (second, started) = (started.elapsed(), Instant::now());
        assert!(stream.rest());
        stream.go_on()?;
        println!(
            "opened in {first:?}, again in {second:?}, and stopped and started in {:?}",
            started.elapsed()
        );
        Ok(Counted(stream, Arc::clone(&self.1)))
    }
}

impl<S: Stream> Stream for Counted<S> {
    fn rest(&mut self) -> bool {
        self.0.rest()
    }

    fn go_on(&mut self) -> Result<(), String> {
        self.0.go_on()
    }

    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> Result<(), String> {
        let mut taken = 0;
        self.0.exchange(&mut |samples| {
            taken += samples.len() / FRAME_BYTES;
            with(samples);
            assert!(samples.iter().all(|byte| *byte == 0), "only silence is played here");
        })?;
        self.1.lock().unwrap().push((Instant::now(), taken));
        Ok(())
    }
}

/// Opens the PC's own speaker, with samples of zero, at no volume and without an entry in the mixer.
#[test]
#[ignore = "needs a PC with a sound device"]
fn the_pc_s_own_device_takes_silence_at_the_right_rate() {
    const SECONDS: u64 = 10;
    let (served, vmm) = pipe("silence");
    let ring = Arc::new(Ring::new());
    let speaker = Arc::new(Signals::new(PLAYBACK_LINGERS).unwrap());
    let taken = Arc::new(Mutex::new(Vec::new()));
    let count = Arc::clone(&taken);
    let device = move |signals| {
        let mut speaker = Speaker::new("test", signals);
        speaker.is_muted = true;
        Counted(speaker, count)
    };
    let end = Played { ring: Arc::clone(&ring), pace: Pace::default() };
    let line = start("speaker", &speaker, device, end).unwrap();
    thread::scope(|scope| {
        let serving = scope.spawn(|| serve(&served, &ring, &speaker, None));
        // As the card does: what is due by the clock, every few milliseconds.
        let (started, mut sent, mut lost) = (Instant::now(), 0, 0);
        let mut most_waiting = 0;
        while started.elapsed() < Duration::from_secs(SECONDS) {
            thread::sleep(STEP);
            let due = (started.elapsed().as_nanos() * RATE as u128 / 1_000_000_000) as usize - sent;
            for part in vec![0; due * FRAME_BYTES].chunks(4096) {
                let packet = [&[PLAY, 0, 0, 0], part].concat();
                lost += usize::from(!vmm.send(&packet).unwrap());
            }
            sent += due;
            most_waiting = most_waiting.max(ring.waiting());
        }
        println!("{sent} frames sent, {lost} packets lost, at most {most_waiting} frames waited");
        assert_eq!(lost, 0);
        drop(vmm);
        serving.join().unwrap();
    });
    speaker.end();
    line.join().unwrap();

    let taken = taken.lock().unwrap();
    assert!(taken.len() > 100, "the device asked {} times", taken.len());
    let (first, last) = (taken.first().unwrap().0, taken.last().unwrap().0);
    let frames: usize = taken[1..].iter().map(|(_, frames)| frames).sum();
    let rate = frames as f64 / last.duration_since(first).as_secs_f64();
    let longest = taken.windows(2).map(|pair| pair[1].0.duration_since(pair[0].0)).max().unwrap();
    let most = taken[1..].iter().map(|(_, frames)| *frames).max().unwrap();
    println!(
        "{frames} frames in {} steps, {rate:.0} a second, at most {longest:?} and {most} \
         frames between two",
        taken.len(),
    );
    assert!((rate - RATE as f64).abs() < RATE as f64 / 100.0, "{rate} frames a second");
}
