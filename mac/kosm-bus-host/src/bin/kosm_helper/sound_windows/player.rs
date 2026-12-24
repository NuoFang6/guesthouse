// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! `sound-player`: plays a machine's sound from inside a jail ([`kosm_bus_host::sound_player`]). It opens the
//! speaker, gives up the right to, and only then reads what the guest plays. It knows of no microphone.
//!
//! It has the one stream, and ends when its speaker goes. Whoever started it ends it when the user chooses another
//! speaker, which isn't shown to it any more, and starts the next.

use super::wasapi::{self, Speaker};
use super::{
    DEVICE_PATIENCE, Device, FRAME_BYTES, HEADER, LONGEST_PACKET, Line, Next, PLAY, PLAYBACK_LINGERS, Pace,
    Played, Ring, Signals,
};
use crate::pace::RATE;
use guesthouse_jail::windows::applied;
use guesthouse_jail::windows::from_inside::limit_itself;
use kosm_bus_host::packet_pipe::PacketPipe;
use kosm_bus_host::sound_player::{End, take};
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How long it stays for a guest that plays nothing. The next sound starts another one.
const STAYS: Duration = Duration::from_secs(60);
/// How much of the guest's it reads in a second: four times what a guest plays, so that one that was held up for a
/// moment gets through. The VMM loses what is more.
const MOST_A_SECOND: usize = 4 * RATE * FRAME_BYTES;
/// What reading a packet counts for beside its bytes, so that very many small ones are no way around that.
const A_PACKET: usize = 128;
/// How much it reads at once after a while without any.
const AT_ONCE: usize = 128 * 1024;

/// How long it may go on without the VMM, should Windows' sound not let go of it.
const GOES_WITHIN: Duration = Duration::from_secs(2);
/// How long Windows may take to open the speaker.
const OPENS_WITHIN: Duration = Duration::from_secs(20);
/// The most that it allocates. What it does is pass samples on.
const MEMORY: usize = 64 << 20;

/// How much may be read now.
pub(super) struct Allowance {
    /// Less than nothing after a packet that was more than there was left.
    left: i64,
    since: Instant,
}

impl Allowance {
    pub(super) fn new(now: Instant) -> Self {
        Self { left: AT_ONCE as i64, since: now }
    }

    /// Takes a packet of `size` out of it, and says how long to wait before the next one is read.
    pub(super) fn take(&mut self, size: usize, now: Instant) -> Duration {
        let passed = now.saturating_duration_since(self.since).min(Duration::from_secs(1));
        let more = passed.as_micros() as i64 * MOST_A_SECOND as i64 / 1_000_000;
        // A time too short to count for anything is counted with the next.
        if more != 0 {
            self.since = now;
        }
        self.left = (self.left + more).min(AT_ONCE as i64) - (size + A_PACKET) as i64;
        let missing = self.left.min(0).unsigned_abs();
        Duration::from_micros((missing * 1_000_000).div_ceil(MOST_A_SECOND as u64))
    }
}

/// The samples of a packet of the VMM's, if that is what it has. Half a frame at its end is none.
fn samples_of(packet: &[u8]) -> Option<&[u8]> {
    let [PLAY, _, _, _, samples @ ..] = packet else { return None };
    let whole = &samples[..samples.len() - samples.len() % FRAME_BYTES];
    (!whole.is_empty()).then_some(whole)
}

/// Reads the VMM's packets until it goes, or sends one that is longer than any of its.
pub(super) fn listen(pipe: &PacketPipe, ring: &Ring, speaker: &Signals) -> Result<(), String> {
    let mut packet = [0; LONGEST_PACKET];
    let mut allowance = Allowance::new(Instant::now());
    loop {
        match pipe.receive(&mut packet, None) {
            Ok(Some(size @ 1..)) => {
                if let Some(samples) = samples_of(&packet[..size]) {
                    speaker.is_used(Instant::now());
                    ring.write(samples);
                }
                let wait = allowance.take(size, Instant::now());
                if !wait.is_zero() {
                    thread::sleep(wait);
                }
            }
            Ok(_) => return Ok(()),
            Err(error) => return Err(format!("what the machine plays can't be read: {error}")),
        }
    }
}

/// There is no device but the one that was opened.
struct NoOther<S>(PhantomData<S>);

impl<S: super::Stream> Device for NoOther<S> {
    type Stream = S;

    fn open(&mut self) -> Result<S, String> {
        Err("there is another speaker".to_owned())
    }
}

/// Plays what comes into the ring, on this thread, until there is a reason to end.
pub(super) fn play<S: super::Stream>(
    stream: S,
    ring: Arc<Ring>,
    signals: &Arc<Signals>,
    stays: Duration,
) -> End {
    let end = Played { ring, pace: Pace::default() };
    let mut line = Line::new(NoOther(PhantomData), end, Arc::clone(signals));
    // Why there is no second stream is said by how this ends.
    (line.stream, line.has_complained) = (Some(stream), true);
    let mut rests_since = None;
    // The stream is there from the start, and the guest may play nothing yet.
    signals.is_used(Instant::now());
    while !signals.is_ending.load(Ordering::Acquire) {
        let now = Instant::now();
        match line.step(now) {
            Next::Listen => {
                rests_since = None;
                signals.ready.wait(Some(DEVICE_PATIENCE));
            }
            Next::Retry(_) => return End::NoLongerThere,
            Next::Sleep => {
                let left = stays.saturating_sub(now - *rests_since.get_or_insert(now));
                if left.is_zero() {
                    return End::Silence;
                }
                signals.wake.wait(Some(left));
            }
        }
    }
    End::Machine
}

struct Arguments {
    handles: String,
    name: String,
}

fn parse(args: &[String]) -> Result<Arguments, String> {
    let (mut handles, mut name) = (None, String::new());
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--handles" => handles = Some(value.clone()),
            "--name" => name = value.clone(),
            other => return Err(format!("sound-player: unknown flag '{other}'")),
        }
    }
    Ok(Arguments { handles: handles.ok_or("sound-player requires --handles")?, name })
}

pub(crate) fn run(args: &[String]) -> Result<End, String> {
    let Arguments { handles, name } = parse(args)?;
    // SAFETY: whoever starts this program hands it these for this, and this is the one time that they are taken.
    let (pipe, to_play) = unsafe { take(&handles) }.map_err(|error| format!("sound-player: {error}"))?;
    let is = applied();
    if !(is.contained() && is.no_dynamic_code && is.no_child_processes) {
        return Err(format!("sound-player: it isn't in its jail: {is:?}"));
    }
    let failed = |error: std::io::Error| format!("sound-player: {error}");
    // One more fence around what the container and Windows' policies keep it from, and no reason to be silent.
    if let Err(error) = limit_itself(MEMORY) {
        eprintln!("guesthouse-kosm-helper sound-player: it has no job of its own: {error}");
    }
    let pipe = Arc::new(pipe);
    pipe.end_with_it(GOES_WITHIN, End::Machine as u32).map_err(failed)?;
    let is_open = Arc::new(AtomicBool::new(false));
    {
        let is_open = Arc::clone(&is_open);
        thread::spawn(move || {
            thread::sleep(OPENS_WITHIN);
            if !is_open.load(Ordering::Acquire) {
                std::process::abort();
            }
        });
    }
    let signals = Arc::new(Signals::new(PLAYBACK_LINGERS).map_err(failed)?);
    let mut speaker = Speaker::new(&name, Arc::clone(&signals));
    // This doesn't work with the other token.
    speaker.prepare()?;
    wasapi::hurry();
    let opened = to_play.once(|| speaker.open()).map_err(failed)?;
    is_open.store(true, Ordering::Release);
    let stream = match opened {
        Ok(stream) => stream,
        Err(why) => {
            eprintln!("guesthouse-kosm-helper sound-player: {why}");
            return Ok(End::NoSpeaker);
        }
    };

    let ring = Arc::new(Ring::new());
    let went_wrong = Arc::new(AtomicBool::new(false));
    {
        let (ring, signals, went_wrong) = (Arc::clone(&ring), Arc::clone(&signals), Arc::clone(&went_wrong));
        let reader = thread::Builder::new().name("reader".into());
        let read = move || {
            if let Err(why) = listen(&pipe, &ring, &signals) {
                eprintln!("guesthouse-kosm-helper sound-player: {why}");
                went_wrong.store(true, Ordering::Release);
            }
            signals.end();
        };
        reader.spawn(read).map_err(failed)?;
    }
    let end = play(stream, ring, &signals, STAYS);
    if went_wrong.load(Ordering::Acquire) { Err("sound-player: it ends".to_owned()) } else { Ok(end) }
}

const _: () = assert!(AT_ONCE > LONGEST_PACKET + A_PACKET && HEADER == 4);
