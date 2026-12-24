// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Serves one VMM. One thread reads what it asks and never waits for the camera. The other has the camera, and
//! only while the first hears that the guest uses its own.

use super::media::{First, names};
use super::picture::{Format, Layout, for_guest};
use guesthouse_jail::windows::from_inside::limit_itself;
use guesthouse_jail::windows::take_named;
use kosm_bus_host::camera::{
    HANDLES, HEIGHT, IS_OFF, IS_ON, LINGERS, LONGEST_PACKET, PICTURE_BYTES, PICTURE_EVERY, WIDTH, asked,
    in_parts, made_up,
};
use kosm_bus_host::packet_pipe::{Container, PacketPipe};
use kosm_bus_host::sound_player::End;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

const USAGE: &str = r"Usage: guesthouse-camera-helper --sock \\.\pipe\<name> [--container <SID>] [--made-up <0|1>]
       guesthouse-camera-helper --handles camera=<handle> [--made-up <0|1>]
       guesthouse-camera-helper list";
/// A VMM that hasn't come by then won't, and this program would be left over.
const VMM_PATIENCE: Duration = Duration::from_secs(60);
/// How long the camera's thread waits for a picture before it looks whether it is still wanted.
const PICTURE_PATIENCE: Duration = Duration::from_millis(100);
/// How long a part of a picture waits for the VMM to read the ones before it.
const ROOM_PATIENCE: Duration = Duration::from_millis(250);
/// A camera that couldn't be had, as another program has it for itself, is tried again after this.
const TRY_AGAIN: Duration = Duration::from_secs(1);
/// A picture that comes this much too early is on time, as no camera is exact.
const EARLY: Duration = Duration::from_millis(10);
const PATIENCE_AT_THE_END: Duration = Duration::from_secs(1);
/// One that was handed its pipe ends when nobody asked for so long. The next question starts another one.
const STAYS: Duration = Duration::from_secs(60);
/// How long it may go on without the VMM, should the camera's driver not let go of it.
const GOES_WITHIN: Duration = Duration::from_secs(2);
/// The most that it allocates. A large picture is some 12 MB, and Windows keeps a few of them.
const MEMORY: usize = 512 << 20;

/// A picture as the camera gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raw {
    pub format: Format,
    pub bytes: Vec<u8>,
}

/// A camera that is on. Dropping it turns it off.
pub trait Stream {
    /// The next picture, or none if none came for this long. An error is the stream's end.
    fn next(&mut self, patience: Duration) -> Result<Option<Raw>, String>;
}

pub trait Camera {
    fn open(&mut self) -> Result<Box<dyn Stream>, String>;
}

/// Pictures that are made up, for a machine that is only tried out. No camera is touched.
struct MadeUp;

struct MadeUpStream(u32);

impl Camera for MadeUp {
    fn open(&mut self) -> Result<Box<dyn Stream>, String> {
        Ok(Box::new(MadeUpStream(0)))
    }
}

impl Stream for MadeUpStream {
    fn next(&mut self, _: Duration) -> Result<Option<Raw>, String> {
        thread::sleep(PICTURE_EVERY / 3);
        self.0 = self.0.wrapping_add(1);
        let format = Format::new(Layout::Yuy2, WIDTH, HEIGHT, None).ok_or("no such size")?;
        Ok(Some(Raw { format, bytes: made_up(self.0) }))
    }
}

/// What the thread that reads tells the one with the camera.
#[derive(Default)]
struct Wanted {
    now: Mutex<Use>,
    changed: Condvar,
}

#[derive(Default)]
struct Use {
    /// When the VMM asked last, and for which use of the camera.
    asked: Option<(Instant, u32)>,
    is_over: bool,
}

impl Use {
    fn current(&self, now: Instant) -> Option<u32> {
        let (at, number) = self.asked.filter(|_| !self.is_over)?;
        (now.saturating_duration_since(at) < LINGERS).then_some(number)
    }
}

impl Wanted {
    fn lock(&self) -> MutexGuard<'_, Use> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ask(&self, of_use: u32) {
        self.lock().asked = Some((Instant::now(), of_use));
        self.changed.notify_one();
    }

    fn end(&self) {
        self.lock().is_over = true;
        self.changed.notify_one();
    }

    fn current(&self) -> Option<u32> {
        self.lock().current(Instant::now())
    }

    /// Sleeps until the camera is wanted, and says whether it ever will be.
    fn wait(&self) -> bool {
        let is_idle = |now: &mut Use| !now.is_over && now.current(Instant::now()).is_none();
        let waited = self.changed.wait_while(self.lock(), is_idle);
        !waited.unwrap_or_else(PoisonError::into_inner).is_over
    }

    /// Waits for so long, or until there is nothing more to wait for.
    fn pause(&self, time: Duration) {
        drop(self.changed.wait_timeout_while(self.lock(), time, |now| !now.is_over));
    }
}

/// Has the camera while it is wanted, until the VMM has gone. `send` says whether the VMM took the packet.
fn film(wanted: &Wanted, camera: &mut dyn Camera, mut send: impl FnMut(&[u8]) -> bool) {
    let mut has_complained = false;
    while wanted.wait() {
        let mut stream = match camera.open() {
            Ok(stream) => stream,
            Err(why) => {
                if !std::mem::replace(&mut has_complained, true) {
                    say(&format!("the guest has no picture from the PC's camera: {why}"));
                }
                wanted.pause(TRY_AGAIN);
                continue;
            }
        };
        has_complained = false;
        say(IS_ON);
        let mut due = Instant::now();
        let ended = loop {
            let Some(of_use) = wanted.current() else { break None };
            let raw = match stream.next(PICTURE_PATIENCE) {
                Ok(Some(raw)) => raw,
                Ok(None) => continue,
                Err(why) => break Some(why),
            };
            let now = Instant::now();
            if now + EARLY < due {
                continue;
            }
            due = (due + PICTURE_EVERY).max(now);
            if let Some(picture) = for_guest(&raw.format, &raw.bytes) {
                debug_assert_eq!(picture.len(), PICTURE_BYTES);
                in_parts(of_use, &picture, &mut send);
            }
        };
        drop(stream);
        match ended {
            None => say(IS_OFF),
            Some(why) => {
                say(&format!("the PC's camera stopped: {why}"));
                say(IS_OFF);
                wanted.pause(TRY_AGAIN);
            }
        }
    }
}

fn say(what: &str) {
    eprintln!("guesthouse-camera-helper: {what}");
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Arguments {
    pipe: PathBuf,
    container: Option<Container>,
    /// The end of the pipe, served by whoever started this.
    handles: Option<String>,
    is_made_up: bool,
}

fn parse(args: &[String]) -> Result<Arguments, String> {
    let mut found = Arguments::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("missing value for {flag}\n{USAGE}"))?;
        match flag.as_str() {
            "--sock" => found.pipe = value.into(),
            "--handles" => found.handles = Some(value.clone()),
            "--container" => found.container = Some(value.parse()?),
            "--made-up" => {
                found.is_made_up = match value.as_str() {
                    "0" => false,
                    "1" => true,
                    other => return Err(format!("--made-up is 0 or 1, not '{other}'")),
                }
            }
            other => return Err(format!("unknown flag '{other}'\n{USAGE}")),
        }
    }
    if found.pipe.as_os_str().is_empty() != found.handles.is_some() {
        return Err(USAGE.to_owned());
    }
    Ok(found)
}

/// Waits until the VMM is there, and says whether it came in time. It has something to say at once. Whoever leaves
/// without a word only looked for the pipe.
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

/// Serves one VMM, and ends with it.
pub fn run(args: &[String]) -> Result<End, String> {
    if args == ["list"] {
        names()?.iter().for_each(|name| println!("{name}"));
        return Ok(End::Machine);
    }
    let args = parse(args)?;
    if args.is_made_up { run_with(&args, MadeUp) } else { run_with(&args, First) }
}

fn run_with(args: &Arguments, camera: impl Camera + Send + 'static) -> Result<End, String> {
    if let Some(handles) = &args.handles {
        // SAFETY: the starter handed the pipe down for this alone, and it's taken once.
        let pipe = unsafe { take_named("camera", HANDLES, handles) };
        let pipe = pipe.and_then(|[pipe]| PacketPipe::handed_down(pipe));
        let pipe = Arc::new(pipe.map_err(|error| error.to_string())?);
        // It works without this too.
        if let Err(error) = limit_itself(MEMORY) {
            say(&format!("it has no job of its own: {error}"));
        }
        pipe.end_with_it(GOES_WITHIN, End::Machine as u32).map_err(|error| error.to_string())?;
        return serve(&pipe, camera, Some(STAYS));
    }
    let failed = |what: &str| {
        let what = format!("{what} {}", args.pipe.display());
        move |error: io::Error| format!("{what}: {error}")
    };
    let pipe = PacketPipe::serve_for(&args.pipe, args.container.as_ref()).map_err(failed("make the pipe"))?;
    if !meet(&pipe, VMM_PATIENCE).map_err(failed("wait at"))? {
        return Err(format!("no VMM came to {}", args.pipe.display()));
    }
    serve(&Arc::new(pipe), camera, None)
}

/// Answers the VMM until it has gone, or until it has asked nothing for as long as this `stays`.
fn serve(
    pipe: &Arc<PacketPipe>,
    mut camera: impl Camera + Send + 'static,
    stays: Option<Duration>,
) -> Result<End, String> {
    let wanted = Arc::new(Wanted::default());
    let filming = {
        let (wanted, pipe) = (Arc::clone(&wanted), Arc::clone(pipe));
        // The camera is opened and let go on this thread, as COM's things stay there.
        let film = move || {
            film(&wanted, &mut camera, |packet| pipe.send_within(packet, ROOM_PATIENCE).unwrap_or(false));
        };
        thread::Builder::new().name("camera".into()).spawn(film)
    };
    let filming = filming.map_err(|error| format!("start the camera's thread: {error}"))?;
    let mut packet = [0; LONGEST_PACKET];
    let mut last = Instant::now();
    let end = loop {
        match pipe.receive(&mut packet, stays.map(|stays| stays.saturating_sub(last.elapsed()))) {
            Ok(Some(size @ 1..)) => {
                if let Some(of_use) = asked(&packet[..size]) {
                    last = Instant::now();
                    wanted.ask(of_use);
                }
            }
            Ok(None) if stays.is_none_or(|stays| last.elapsed() < stays) => {}
            Ok(None) => break End::Silence,
            Ok(Some(0)) | Err(_) => break End::Machine,
        }
    };
    wanted.end();
    // A camera that doesn't answer is off when this process has ended.
    let until = Instant::now() + PATIENCE_AT_THE_END;
    while !filming.is_finished() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    Ok(end)
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
