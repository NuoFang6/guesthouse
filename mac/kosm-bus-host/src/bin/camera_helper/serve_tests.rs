// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The helper with cameras that are made up. None of these opens one of the PC's.

use super::*;
use kosm_bus_host::camera::{HELLO, Picture, ask};
use std::sync::atomic::{AtomicU32, Ordering};

const SOON: Duration = Duration::from_secs(5);

/// How often it was turned on, and whether it is on.
#[derive(Default)]
struct Light {
    turned_on: AtomicU32,
    is_on: AtomicU32,
}

impl Light {
    fn is_on(&self) -> bool {
        self.is_on.load(Ordering::SeqCst) == 1
    }
}

/// A camera with a light. It refuses to open, or breaks after some pictures, as it is told.
struct Lit {
    light: Arc<Light>,
    refuses: u32,
    pictures: u32,
}

struct LitStream(Arc<Light>, MadeUpStream, u32);

impl Camera for Lit {
    fn open(&mut self) -> Result<Box<dyn Stream>, String> {
        if self.refuses > 0 {
            self.refuses -= 1;
            return Err("another program has it".into());
        }
        self.light.turned_on.fetch_add(1, Ordering::SeqCst);
        self.light.is_on.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(LitStream(Arc::clone(&self.light), MadeUpStream(0), self.pictures)))
    }
}

impl Stream for LitStream {
    fn next(&mut self, patience: Duration) -> Result<Option<Raw>, String> {
        self.2 = self.2.checked_sub(1).ok_or("somebody pulled it out")?;
        self.1.next(patience)
    }
}

impl Drop for LitStream {
    fn drop(&mut self) {
        self.0.is_on.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A helper on a pipe of its own, with the VMM's end of it.
struct Helper {
    light: Arc<Light>,
    vmm: PacketPipe,
    runs: thread::JoinHandle<Result<End, String>>,
}

impl Helper {
    fn new(refuses: u32, pictures: u32) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let pipe = PathBuf::from(format!(r"\\.\pipe\guesthouse-test-camera-{}-{next}", std::process::id()));
        let light = Arc::<Light>::default();
        let camera = Lit { light: Arc::clone(&light), refuses, pictures };
        let args = Arguments { pipe: pipe.clone(), ..Arguments::default() };
        let runs = thread::spawn(move || run_with(&args, camera));
        let started = Instant::now();
        let vmm = loop {
            match PacketPipe::connect(&pipe) {
                Ok(vmm) => break vmm,
                Err(error) => assert!(started.elapsed() < SOON, "{error}"),
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert!(vmm.send(&HELLO).unwrap());
        Self { light, vmm, runs }
    }

    /// Asks until there is a picture.
    fn picture(&self, of_use: u32) -> Vec<u8> {
        let (started, mut picture, mut packet) = (Instant::now(), Picture::new(of_use), [0; LONGEST_PACKET]);
        let mut again = Instant::now();
        while started.elapsed() < SOON {
            if Instant::now() >= again {
                self.vmm.send(&ask(of_use)).unwrap();
                again += Duration::from_millis(100);
            }
            let size = self.vmm.receive(&mut packet, Some(Duration::from_millis(50))).unwrap();
            if let Some(whole) = size.and_then(|size| picture.take(&packet[..size])) {
                return whole;
            }
        }
        panic!("no picture came");
    }

    fn is_dark_soon(&self) -> bool {
        let started = Instant::now();
        while self.light.is_on() && started.elapsed() < SOON {
            // What is on its way is read, as the VMM does.
            let _ = self.vmm.receive(&mut [0; LONGEST_PACKET], Some(Duration::from_millis(5)));
        }
        !self.light.is_on()
    }
}

fn number(picture: &[u8]) -> u32 {
    u32::from_le_bytes(picture[..4].try_into().unwrap())
}

#[test]
fn the_camera_is_on_only_while_the_vmm_asks() {
    let helper = Helper::new(0, u32::MAX);
    thread::sleep(Duration::from_millis(700));
    assert_eq!(helper.light.turned_on.load(Ordering::SeqCst), 0, "nobody asked yet");
    for of_use in [1, 2] {
        let picture = helper.picture(of_use);
        assert!(helper.light.is_on());
        assert!(picture == made_up(number(&picture)), "a picture was changed on its way");
        assert!(number(&helper.picture(of_use)) > number(&picture), "it stands still");
        assert!(helper.is_dark_soon(), "it stayed on");
        assert_eq!(helper.light.turned_on.load(Ordering::SeqCst), of_use);
    }
    drop(helper.vmm);
    helper.runs.join().unwrap().unwrap();
}

/// Whether it's on at that moment or not, it goes with the VMM.
#[test]
fn it_ends_with_the_vmm_and_the_camera_is_off_then() {
    let helper = Helper::new(0, u32::MAX);
    helper.picture(1);
    let started = Instant::now();
    drop(helper.vmm);
    helper.runs.join().unwrap().unwrap();
    assert!(!helper.light.is_on());
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
}

/// One that was handed its pipe goes once nobody films, and leaves the pipe to the next one.
#[test]
fn a_helper_that_was_handed_the_pipe_ends_after_a_while_and_the_next_goes_on() {
    let name = format!(r"\\.\pipe\guesthouse-test-camera-{}-handed", std::process::id());
    let served = PacketPipe::serve(name.as_ref()).unwrap();
    let mut vmm = Some(PacketPipe::connect(name.as_ref()).unwrap());
    assert!(served.accept(SOON).unwrap());
    for of_use in [1, 2] {
        let pipe = PacketPipe::handed_down(served.for_a_helper().unwrap()).unwrap();
        let light = Arc::<Light>::default();
        let camera = Lit { light: Arc::clone(&light), refuses: 0, pictures: u32::MAX };
        let runs = thread::spawn(move || serve(&Arc::new(pipe), camera, Some(Duration::from_millis(700))));
        let helper = Helper { light, vmm: vmm.take().unwrap(), runs };
        helper.picture(of_use);
        assert_eq!(helper.runs.join().unwrap(), Ok(End::Silence));
        assert!(!helper.light.is_on());
        vmm = Some(helper.vmm);
    }
}

#[test]
fn a_vmm_that_doesnt_read_leaves_nothing_on() {
    let helper = Helper::new(0, u32::MAX);
    helper.vmm.send(&ask(1)).unwrap();
    let started = Instant::now();
    while !helper.light.is_on() {
        assert!(started.elapsed() < SOON);
        thread::sleep(Duration::from_millis(5));
    }
    while helper.light.is_on() {
        assert!(started.elapsed() < SOON, "it waits for room for ever");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_camera_that_is_taken_or_pulled_out_is_tried_again_while_it_is_wanted() {
    let helper = Helper::new(1, 4);
    helper.picture(1);
    while helper.light.turned_on.load(Ordering::SeqCst) < 2 {
        helper.picture(1);
    }
    assert!(helper.is_dark_soon());
}

#[test]
fn what_is_no_question_turns_nothing_on() {
    let helper = Helper::new(0, u32::MAX);
    for packet in [&[1][..], &[1, 0, 0, 0], &[2, 0, 0, 0, 1, 0, 0, 0], &[1; 8], &[0; LONGEST_PACKET]] {
        assert!(helper.vmm.send_within(packet, SOON).unwrap());
    }
    thread::sleep(Duration::from_millis(200));
    assert_eq!(helper.light.turned_on.load(Ordering::SeqCst), 0);
}

#[test]
fn its_command_line_is_checked() {
    let parse = |line: &str| parse(&line.split(' ').map(str::to_owned).collect::<Vec<_>>());
    let pipe = PathBuf::from(r"\\.\pipe\one");
    let plain = Arguments { pipe, ..Arguments::default() };
    assert_eq!(parse(r"--sock \\.\pipe\one").unwrap(), plain);
    assert!(parse(r"--sock \\.\pipe\one --made-up 1").unwrap().is_made_up);
    assert_eq!(parse("--handles camera=8").unwrap().handles.as_deref(), Some("camera=8"));
    for wrong in [
        "",
        "--sock",
        "--made-up 1",
        r"--sock \\.\pipe\one --made-up yes",
        "--camera 1",
        r"--sock \\.\pipe\one --handles camera=8",
    ] {
        parse(wrong).unwrap_err();
    }
}
