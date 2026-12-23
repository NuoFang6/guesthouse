// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The whole program on its pipe, with a made-up speaker and microphone.

use super::*;
use std::path::Path;
use std::sync::atomic::AtomicUsize;

#[allow(dead_code)] // the pipe's own tests need the others
#[path = "../../../../packet_pipe/strangers.rs"]
mod strangers;

/// What was wanted of a device.
#[derive(Default)]
struct Asked {
    opened: AtomicUsize,
    open_now: AtomicUsize,
}

impl Asked {
    fn opened(&self) -> usize {
        self.opened.load(Ordering::SeqCst)
    }

    fn open_now(&self) -> usize {
        self.open_now.load(Ordering::SeqCst)
    }
}

struct Pretended(Arc<Asked>, Arc<Signals>);

/// Hears frames that count up, a period at a time, or plays them to nobody.
struct Pretending(Arc<Asked>, Arc<Signals>, u32);

fn pretend(asked: Arc<Asked>) -> impl FnOnce(&str, Arc<Signals>) -> Pretended + Send + 'static {
    move |_, signals| Pretended(asked, signals)
}

impl Device for Pretended {
    type Stream = Pretending;

    fn open(&mut self) -> Result<Pretending, String> {
        self.0.opened.fetch_add(1, Ordering::SeqCst);
        self.0.open_now.fetch_add(1, Ordering::SeqCst);
        self.1.ready.set();
        Ok(Pretending(Arc::clone(&self.0), Arc::clone(&self.1), 1))
    }
}

impl Stream for Pretending {
    /// It could be kept, which nobody may do with a microphone.
    fn rest(&mut self) -> bool {
        true
    }

    fn go_on(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> Result<(), String> {
        let frames = self.2..self.2 + PERIOD_FRAMES as u32;
        self.2 = frames.end;
        with(&mut frames.flat_map(u32::to_ne_bytes).collect::<Vec<_>>());
        thread::sleep(PERIOD);
        self.1.ready.set();
        Ok(())
    }
}

impl Drop for Pretending {
    fn drop(&mut self) {
        self.0.open_now.fetch_sub(1, Ordering::SeqCst);
    }
}

fn wait_for(what: &str, is_so: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !is_so() {
        assert!(Instant::now() < until, "waited for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

struct Program {
    pipe: PathBuf,
    speaker: Arc<Asked>,
    microphone: Arc<Asked>,
    running: JoinHandle<Result<(), String>>,
}

impl Program {
    fn start(of: &str, more: &[&str]) -> Self {
        let pipe = name(of);
        let args = [&["--sock", pipe.to_str().unwrap()], more].concat();
        let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        let (speaker, microphone) = (Arc::<Asked>::default(), Arc::<Asked>::default());
        let (to_speaker, to_microphone) = (pretend(Arc::clone(&speaker)), pretend(Arc::clone(&microphone)));
        let running = thread::spawn(move || run_on(&args, to_speaker, to_microphone));
        // As whoever starts the VMM next may do.
        wait_for("the pipe", || pipe.exists());
        Self { pipe, speaker, microphone, running }
    }

    fn vmm(&self) -> PacketPipe {
        vmm_at(&self.pipe)
    }

    fn ends(self) {
        wait_for("the end", || self.running.is_finished());
        self.running.join().unwrap().unwrap();
        assert_eq!((self.speaker.open_now(), self.microphone.open_now()), (0, 0));
    }
}

fn vmm_at(pipe: &Path) -> PacketPipe {
    let vmm = PacketPipe::connect(pipe).unwrap();
    assert!(vmm.send(&[0; HEADER]).unwrap());
    vmm
}

const SOUND: [u8; 8] = [PLAY, 0, 0, 0, 1, 2, 3, 4];
const LISTEN: [u8; HEADER] = [RECORD, 0, 0, 0];

#[test]
fn without_capture_there_is_no_microphone_whatever_the_vmm_asks() {
    for more in [&[][..], &["--capture", "0"]] {
        let program = Program::start("no-capture", more);
        let vmm = program.vmm();
        for _ in 0..20 {
            vmm.send(&LISTEN).unwrap();
            thread::sleep(PERIOD);
        }
        // It has read all that when it opens the speaker.
        vmm.send(&SOUND).unwrap();
        wait_for("the speaker", || program.speaker.opened() == 1);
        assert_eq!(vmm.receive(&mut [0; LONGEST_PACKET], Some(Duration::from_millis(100))).unwrap(), None);
        assert_eq!(program.microphone.opened(), 0);
        drop(vmm);
        program.ends();
    }
}

#[test]
fn the_microphone_is_open_while_the_guest_records_and_closed_after() {
    let program = Program::start("capture", &["--capture", "1"]);
    let (vmm, mut packet) = (program.vmm(), [0; LONGEST_PACKET]);
    // Playing is no recording.
    vmm.send(&SOUND).unwrap();
    assert_eq!(vmm.receive(&mut packet, Some(Duration::from_millis(100))).unwrap(), None);
    assert_eq!((program.speaker.opened(), program.microphone.opened()), (1, 0));

    vmm.send(&LISTEN).unwrap();
    let mut last = 0;
    for _ in 0..10 {
        let size = vmm.receive(&mut packet, Some(Duration::from_secs(5))).unwrap().unwrap();
        assert_eq!(size, PERIOD_FRAMES * FRAME_BYTES);
        for frame in packet[..size].as_chunks::<FRAME_BYTES>().0 {
            last += 1;
            assert_eq!(u32::from_ne_bytes(*frame), last);
        }
    }
    // It isn't asked for again, so it is closed, while the VMM and the speaker go on.
    wait_for("the microphone's end", || program.microphone.open_now() == 0);
    while vmm.receive(&mut packet, Some(Duration::ZERO)).unwrap().is_some() {}
    assert_eq!(vmm.receive(&mut packet, Some(Duration::from_millis(100))).unwrap(), None);
    assert_eq!((program.speaker.open_now(), program.microphone.opened()), (1, 1));
    vmm.send(&LISTEN).unwrap();
    wait_for("the microphone again", || program.microphone.opened() == 2);
    drop(vmm);
    program.ends();
}

#[test]
fn whoever_only_looks_for_the_pipe_is_not_the_vmm() {
    let program = Program::start("looks", &[]);
    for _ in 0..5 {
        drop(PacketPipe::connect(&program.pipe).unwrap());
        thread::sleep(PERIOD);
    }
    assert!(!program.running.is_finished());
    let vmm = program.vmm();
    vmm.send(&SOUND).unwrap();
    wait_for("the speaker", || program.speaker.opened() == 1);
    drop(vmm);
    program.ends();

    // A VMM that doesn't come isn't waited for longer because of them, nor because of one who stays.
    let served = PacketPipe::serve(&name("nobody")).unwrap();
    let patience = Duration::from_millis(300);
    let (started, is_over) = (Instant::now(), AtomicBool::new(false));
    thread::scope(|scope| {
        scope.spawn(|| {
            while !is_over.load(Ordering::SeqCst) && started.elapsed() < patience * 10 {
                let _ = name("nobody").exists();
                thread::sleep(Duration::from_millis(5));
            }
        });
        assert!(!meet(&served, patience).unwrap());
        is_over.store(true, Ordering::SeqCst);
    });
    assert!((patience..patience * 10).contains(&started.elapsed()), "{:?}", started.elapsed());
    let served = PacketPipe::serve(&name("silent")).unwrap();
    let _silent = PacketPipe::connect(&name("silent")).unwrap();
    assert!(!meet(&served, patience).unwrap());
}

#[test]
fn a_vmm_in_the_container_it_is_told_of_gets_in_and_is_ended_with() {
    use strangers::Stranger;
    let vmm = Stranger::contained("guesthouse.test.machine");
    let program = Program::start("contained", &["--container", &vmm.container]);
    let another = Stranger::contained("guesthouse.test.other");
    assert!(another.does(|| PacketPipe::connect(&program.pipe)).is_err());
    // Its guest makes no sound.
    drop(vmm.does(|| vmm_at(&program.pipe)));
    program.ends();
}

#[test]
fn the_flags_say_what_there_is_and_wrong_ones_are_refused() {
    let parse = |args: &[&str]| parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
    let plain = parse(&["--sock", r"\\.\pipe\x", "--name", "Work"]).unwrap();
    let wanted = Arguments { pipe: r"\\.\pipe\x".into(), name: "Work".into(), ..Arguments::default() };
    assert_eq!(plain, wanted);
    assert!(parse(&["--sock", r"\\.\pipe\x", "--capture", "1"]).unwrap().has_microphone);
    for wrong in [
        &["--capture", "1"][..],
        &["--sock"],
        &["--sock", "x", "--capture", "yes"],
        // All containers there are.
        &["--sock", "x", "--container", "S-1-15-2-1"],
        &["--loud", "1"],
    ] {
        assert!(parse(wrong).is_err(), "{wrong:?}");
    }
}
