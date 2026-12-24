// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `sound-helper` on Windows: plays what the VMM's sound card gives it, and hands it the microphone while
//! the guest records. The VMM has a pipe to this program and none to the audio service, which is reached
//! through COM and loads much into a process that a jail would have to allow.
//!
//! The packets are those of `sound-helper` on Linux (`sound.rs`), after a first one by which the VMM is told
//! from somebody who only looks for the pipe. One thread reads them and never waits for the sound. The speaker
//! and the microphone each have a thread of their own, which may.
//!
//! This is for a VMM that somebody starts by hand. The service has `sound-player` ([`player`]), which runs in a jail
//! and has no microphone.
//!
//! For whoever starts it: one for each start of a machine, with a new random name for the pipe, and the VMM
//! once that is there ([`kosm_bus_host::packet_pipe`]). A VMM in a container (`Jail::for_machine`) only gets in
//! if `--container` has that one's SID.

pub(super) mod player;
mod wasapi;

#[cfg(test)]
mod tests;

use super::pace::{FRAME_BYTES, Pace, Ring};
use kosm_bus_host::packet_pipe::{Container, PacketPipe};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use self::wasapi::{Event, Microphone, Speaker};

const PLAY: u8 = 1;
/// Said again and again while the guest records. The microphone is let go once it isn't.
const RECORD: u8 = 2;
const HEADER: usize = 4;
const LONGEST_PACKET: usize = HEADER + 8192;
/// How long a silent stream goes on, so that a pause between two sounds doesn't stop it.
const PLAYBACK_LINGERS: Duration = Duration::from_secs(3);
const MICROPHONE_LINGERS: Duration = Duration::from_millis(500);
/// A VMM that hasn't come by then won't, and this program would be left over.
const VMM_PATIENCE: Duration = Duration::from_secs(60);
/// Windows says when there is another device. This is for what it doesn't say, such as a device that
/// another program had for itself.
const TRY_AGAIN: Duration = Duration::from_secs(1);
/// The device has just gone, and Windows takes a moment to choose the next one.
const TRY_AGAIN_SOON: Duration = Duration::from_millis(50);
/// A device that asks for nothing for so long is asked whether it is still there.
const DEVICE_PATIENCE: Duration = Duration::from_millis(100);
const PATIENCE_AT_THE_END: Duration = Duration::from_millis(500);

/// A stream of the PC's sound, open and running.
trait Stream {
    /// Stops it for now, and says whether [`Self::go_on`] can start it again, which takes much less time
    /// than to open one. One that can't is closed.
    fn rest(&mut self) -> bool {
        false
    }
    fn go_on(&mut self) -> Result<(), String> {
        Err("it can't be stopped for a while".to_owned())
    }
    /// Passes on each stretch of samples that is due, to be filled for a speaker or taken from a microphone.
    /// An error is the stream's end.
    fn exchange(&mut self, with: &mut dyn FnMut(&mut [u8])) -> Result<(), String>;
}

/// The device that is the PC's default when it is opened.
trait Device {
    type Stream: Stream;
    fn open(&mut self) -> Result<Self::Stream, String>;
}

/// The guest's side of a line.
trait End {
    /// Whether a stream that isn't used is kept, stopped, or closed.
    const KEEPS_STREAM: bool;
    /// A stream was opened.
    fn begin(&mut self) {}
    fn exchange(&mut self, samples: &mut [u8]);
    /// Nobody will take or give what there is.
    fn drop_all(&mut self) {}
}

/// What other threads tell a line's own.
struct Signals {
    /// When the guest last used it, or none once its thread has found that to be too long ago.
    used: Mutex<Option<Instant>>,
    lingers: Duration,
    /// For a line with nothing open.
    wake: Event,
    /// For an open one: its device has room, or samples.
    ready: Event,
    has_new_device: AtomicBool,
    is_ending: AtomicBool,
}

impl Signals {
    fn new(lingers: Duration) -> io::Result<Self> {
        Ok(Self {
            used: Mutex::default(),
            lingers,
            wake: Event::new()?,
            ready: Event::new()?,
            has_new_device: AtomicBool::new(false),
            is_ending: AtomicBool::new(false),
        })
    }

    fn is_used(&self, now: Instant) {
        if self.used.lock().unwrap_or_else(PoisonError::into_inner).replace(now).is_none() {
            self.wake.set();
        }
    }

    /// Whoever finds that it isn't must sleep until [`Self::wake`].
    fn is_wanted(&self, now: Instant) -> bool {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        *used = used.filter(|last| now.saturating_duration_since(*last) < self.lingers);
        used.is_some()
    }

    /// Called on a thread of Windows', which must not wait.
    fn has_new_device(&self) {
        self.has_new_device.store(true, Ordering::Release);
        self.wake.set();
    }

    fn end(&self) {
        self.is_ending.store(true, Ordering::Release);
        self.wake.set();
        self.ready.set();
    }
}

/// What a line's thread does after a step.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Nothing until it is used.
    Sleep,
    /// Tries again after this, or when it is woken.
    Retry(Duration),
    /// Goes on when the device is ready.
    Listen,
}

/// The way between the guest and a device, which runs only while the guest uses it.
struct Line<D: Device, E: End> {
    // Before the device, which it is of.
    stream: Option<D::Stream>,
    device: D,
    end: E,
    signals: Arc<Signals>,
    /// The stream, if there is one, is stopped until the guest uses it again.
    is_resting: bool,
    again: Option<Instant>,
    has_complained: bool,
}

impl<D: Device, E: End> Line<D, E> {
    fn new(device: D, end: E, signals: Arc<Signals>) -> Self {
        Self { stream: None, device, end, signals, is_resting: false, again: None, has_complained: false }
    }

    fn step(&mut self, now: Instant) -> Next {
        if self.signals.has_new_device.swap(false, Ordering::AcqRel) {
            (self.stream, self.again) = (None, None);
        }
        if !self.signals.is_wanted(now) {
            if !std::mem::replace(&mut self.is_resting, true) {
                let rests = |stream: &mut D::Stream| E::KEEPS_STREAM && stream.rest();
                self.stream = self.stream.take().and_then(|mut stream| rests(&mut stream).then_some(stream));
            }
            self.again = None;
            self.end.drop_all();
            return Next::Sleep;
        }
        if std::mem::take(&mut self.is_resting) {
            // One that can't has lost its device meanwhile.
            self.stream = self.stream.take().and_then(|mut stream| stream.go_on().is_ok().then_some(stream));
        }
        let stream = match &mut self.stream {
            Some(stream) => stream,
            empty => {
                let left = self.again.map_or(Duration::ZERO, |again| again.saturating_duration_since(now));
                if !left.is_zero() {
                    return Next::Retry(left);
                }
                match self.device.open() {
                    Ok(stream) => {
                        self.end.begin();
                        self.has_complained = false;
                        empty.insert(stream)
                    }
                    Err(why) => {
                        if !std::mem::replace(&mut self.has_complained, true) {
                            eprintln!("guesthouse-kosm-helper sound-helper: no sound: {why}");
                        }
                        self.again = Some(now + TRY_AGAIN);
                        return Next::Retry(TRY_AGAIN);
                    }
                }
            }
        };
        if stream.exchange(&mut |samples| self.end.exchange(samples)).is_err() {
            self.stream = None;
            self.again = Some(now + TRY_AGAIN_SOON);
            return Next::Retry(TRY_AGAIN_SOON);
        }
        Next::Listen
    }

    fn run(&mut self) {
        while !self.signals.is_ending.load(Ordering::Acquire) {
            match self.step(Instant::now()) {
                Next::Sleep => self.signals.wake.wait(None),
                Next::Retry(after) => self.signals.wake.wait(Some(after)),
                Next::Listen => self.signals.ready.wait(Some(DEVICE_PATIENCE)),
            }
        }
    }
}

/// Runs a line on a thread of its own, on which the device is made as well, as COM's things stay there.
fn start<D: Device>(
    name: &str,
    signals: &Arc<Signals>,
    device: impl FnOnce(Arc<Signals>) -> D + Send + 'static,
    end: impl End + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    let signals = Arc::clone(signals);
    thread::Builder::new().name(name.into()).spawn(move || {
        wasapi::hurry();
        Line::new(device(Arc::clone(&signals)), end, signals).run();
    })
}

/// What the guest plays, on its way to the speaker. Its volume is the guest's own, and on top of that the one
/// this machine has in Windows' mixer.
struct Played {
    ring: Arc<Ring>,
    pace: Pace,
}

impl End for Played {
    const KEEPS_STREAM: bool = true;

    fn begin(&mut self) {
        // A device that was slow to open let the newest go by, and what is left is of before.
        if self.ring.is_full() {
            self.drop_all();
        }
        self.pace = Pace::default();
    }

    fn exchange(&mut self, samples: &mut [u8]) {
        self.pace.fill(&self.ring, samples);
    }

    fn drop_all(&mut self) {
        self.ring.skip(self.ring.waiting());
    }
}

/// What the microphone hears, on its way to the VMM. One that doesn't read loses it.
struct Heard(Arc<PacketPipe>);

impl End for Heard {
    /// Nobody should have to wonder whether a microphone that is only stopped hears them.
    const KEEPS_STREAM: bool = false;

    fn exchange(&mut self, samples: &mut [u8]) {
        for packet in samples.chunks(LONGEST_PACKET / FRAME_BYTES * FRAME_BYTES) {
            let _ = self.0.send(packet);
        }
    }
}

/// Reads the VMM's packets until it goes. What it says of a microphone it has none of is ignored.
fn serve(pipe: &PacketPipe, ring: &Ring, speaker: &Signals, microphone: Option<&Signals>) {
    let mut packet = [0; LONGEST_PACKET];
    while let Ok(Some(size @ 1..)) = pipe.receive(&mut packet, None) {
        match &packet[..size] {
            [PLAY, _, _, _, samples @ ..] => {
                speaker.is_used(Instant::now());
                ring.write(samples);
            }
            [RECORD, ..] => {
                if let Some(microphone) = microphone {
                    microphone.is_used(Instant::now());
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Arguments {
    pipe: PathBuf,
    name: String,
    has_microphone: bool,
    container: Option<Container>,
}

fn parse(args: &[String]) -> Result<Arguments, String> {
    let mut found = Arguments::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("missing value for {flag}"));
        match flag.as_str() {
            "--sock" | "--socket" => found.pipe = value?.into(),
            "--name" => found.name = value?.clone(),
            "--capture" => {
                found.has_microphone = match value?.as_str() {
                    "0" => false,
                    "1" => true,
                    other => return Err(format!("--capture is 0 or 1, not '{other}'")),
                }
            }
            "--container" => found.container = Some(value?.parse()?),
            other => return Err(format!("sound-helper: unknown flag '{other}'")),
        }
    }
    if found.pipe.as_os_str().is_empty() {
        return Err(r"sound-helper requires --sock \\.\pipe\<name>".to_owned());
    }
    Ok(found)
}

/// Waits until the VMM is there, and says whether it came in time. It has something to say at once. Whoever
/// leaves without a word only looked for the pipe.
fn meet(pipe: &PacketPipe, patience: Duration) -> io::Result<bool> {
    let until = Instant::now() + patience;
    let left = || until.saturating_duration_since(Instant::now());
    while !left().is_zero() {
        // Windows may end a wait a little early.
        if !pipe.accept(left())? {
            continue;
        }
        if let Ok(Some(1..)) = pipe.receive(&mut [0; LONGEST_PACKET], Some(left())) {
            return Ok(true);
        }
        pipe.let_go()?;
    }
    Ok(false)
}

/// Serves one VMM, and ends with it. A PC without sound has a guest without sound, not one that doesn't
/// start.
pub(super) fn run(args: &[String]) -> Result<(), String> {
    run_on(args, Speaker::new, Microphone::new)
}

/// [`run`] with these ways to a speaker and to a microphone, each of which is made on the thread that uses it.
fn run_on<S: Device, M: Device>(
    args: &[String],
    speaker_of: impl FnOnce(&str, Arc<Signals>) -> S + Send + 'static,
    microphone_of: impl FnOnce(&str, Arc<Signals>) -> M + Send + 'static,
) -> Result<(), String> {
    let Arguments { pipe, name, has_microphone, container } = parse(args)?;
    let failed = |what: &str| {
        let what = format!("sound-helper: {what} {}", pipe.display());
        move |error: io::Error| format!("{what}: {error}")
    };
    let served = PacketPipe::serve_for(&pipe, container.as_ref()).map_err(failed("make the pipe"))?;
    let served = Arc::new(served);
    if !meet(&served, VMM_PATIENCE).map_err(failed("wait at"))? {
        return Err(format!("sound-helper: no VMM came to {}", pipe.display()));
    }
    let no_thread = |error: io::Error| format!("sound-helper: start a line: {error}");

    let ring = Arc::new(Ring::new());
    let speaker = Arc::new(Signals::new(PLAYBACK_LINGERS).map_err(no_thread)?);
    let end = Played { ring: Arc::clone(&ring), pace: Pace::default() };
    let title = name.clone();
    let mut lines = vec![(
        start("speaker", &speaker, move |signals| speaker_of(&title, signals), end).map_err(no_thread)?,
        Arc::clone(&speaker),
    )];

    let microphone = if has_microphone {
        let signals = Arc::new(Signals::new(MICROPHONE_LINGERS).map_err(no_thread)?);
        let end = Heard(Arc::clone(&served));
        let line = start("microphone", &signals, move |signals| microphone_of(&name, signals), end)
            .map_err(no_thread)?;
        lines.push((line, Arc::clone(&signals)));
        Some(signals)
    } else {
        None
    };
    serve(&served, &ring, &speaker, microphone.as_deref());
    for (_, signals) in &lines {
        signals.end();
    }
    // A line that waits for the audio service ends with the process.
    let until = Instant::now() + PATIENCE_AT_THE_END;
    while lines.iter().any(|(line, _)| !line.is_finished()) && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
