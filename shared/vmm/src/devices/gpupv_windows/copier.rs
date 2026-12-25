// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The process that has the card copy the screen for one guest (`windows/gpupv/src/copier.rs`), as the VMM has it
//! started and as the processes of the guest's programs get to it. A program says what it wants copied, and hands its
//! surfaces over by their handles, which are checked here. None of them knows of the other's process.
//!
//! There is one for the whole guest, from the first program that wants it to the last one's end.
//!
//! The process that starts the programs starts it too, so it ends with that one, and after the programs' memory was
//! taken out of the guest. No part of it is ever shown to the guest.
//!
//! What it has isn't in the programs' accounts, as no program asked for it. It has a limit of its own instead.

use std::io::{self, ErrorKind, Read, Write};
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_gpupv::ProgramId;
use guesthouse_gpupv::copier::host::{self, Asker, Caller as Asks, Host, Owner, Pipes, Place, State};
use guesthouse_gpupv::copier::wire::{Screen, Word};
use guesthouse_gpupv::handles::{given_to, moved_from, type_of};
use guesthouse_gpupv::pipe::Kernel;
use windows_sys::Win32::System::Memory::{FILE_MAP_READ, FILE_MAP_WRITE};

use super::log::each_line;
use super::outside::{self, Seen};
use super::program::{Common, Out};
use super::starter::{Process, Started};
use super::starts::Caller;

/// How long it may take to end once it's killed.
const PATIENCE: Duration = Duration::from_secs(2);
/// Words of the process that asks that nobody has come to yet. Ours waits for each picture.
const MOST_TO_DO: usize = 1024;
/// How often it's looked how much it has.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// What it may have in memory for the card, with the surfaces that it has open, and in sections, each. It's an
/// estimate.
const MOST_MEMORY: u64 = 4 << 30;
const MOST_HANDLES: u64 = 0x1_0000;
/// So many looks one after the other without a number are told. It's longer than the process may take to start.
const LOOKS_WITHOUT: u32 = 60;

/// The copier for all of a guest's programs, and how many have it.
#[derive(Default)]
pub struct Shared(Mutex<Option<(Runs, usize)>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Option<(Runs, usize)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Runs {
    host: Host,
    line: Arc<InLine>,
}

/// The copier for one program's process. It's started when a program asks for it, and ends with the last of these.
pub struct Copier {
    /// `None` once this is dropped.
    asks: Option<Asks>,
    common: Arc<Common>,
}

/// Where it waits for the start of its process, and whether nobody wants that any more.
#[derive(Default)]
struct InLine {
    is_over: AtomicBool,
    caller: Mutex<Option<Caller>>,
}

impl InLine {
    fn caller(&self) -> MutexGuard<'_, Option<Caller>> {
        self.caller.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Copier {
    /// `asker` is the process that asks, which is `program`'s, and `to` the way to it.
    pub fn new(
        common: &Arc<Common>,
        program: ProgramId,
        asker: BorrowedHandle<'_>,
        to: Sender<Out>,
    ) -> io::Result<Self> {
        let which = common.which;
        let screen = match which.kernel {
            Kernel::Windows => Screen::Card(which.vendor, which.at),
            Kernel::StandIn => Screen::Warp,
        };
        let process = asker.try_clone_to_owned()?;
        let asker = Its { common: Arc::clone(common), program, process, to };
        // While this is locked the last one may still be ending, and then the next comes after it.
        let mut shared = common.copier.lock();
        let (runs, count) = match &mut *shared {
            Some(there) => there,
            None => {
                let line = Arc::new(InLine::default());
                let place = ByStarter { common: Arc::clone(common), line: Arc::clone(&line) };
                let host = Host::new(place, screen, Guests(Arc::clone(common)))?;
                shared.insert((Runs { host, line }, 0))
            }
        };
        *count += 1;
        let asks = Some(runs.host.asker(asker));
        drop(shared);
        Ok(Self { asks, common: Arc::clone(common) })
    }

    /// Does what the process says. An error is something that ours wouldn't say.
    pub fn take(&self, asker: BorrowedHandle<'_>, word: Word) -> io::Result<()> {
        let asks = self.asks.as_ref().ok_or_else(|| io::Error::other("it has no copier any more"))?;
        if asks.to_do() >= MOST_TO_DO {
            return Err(io::Error::other("it asks for copies and doesn't wait for them"));
        }
        match word {
            Word::Prepare => asks.prepare(),
            Word::Open { surface, handle } => {
                // First it's ours alone, so that what is checked is what is passed on.
                let handle = moved_from(asker, handle)?;
                check_surface(handle.as_handle(), self.common.which.kernel)?;
                asks.open(surface, handle);
            }
            Word::Forget { surface } => asks.forget(surface),
            Word::Copy(order) => asks.copy(order),
            Word::Model(model) => asks.model(model),
            word => return Err(io::Error::other(format!("{word:?} isn't for the VMM"))),
        }
        Ok(())
    }
}

impl Drop for Copier {
    fn drop(&mut self) {
        self.asks = None;
        let mut shared = self.common.copier.lock();
        let Some((runs, count)) = &mut *shared else { return };
        *count -= 1;
        if *count > 0 {
            return;
        }
        // The host is dropped after this, and waits for a start that is under way but for none to come.
        runs.line.is_over.store(true, Ordering::Relaxed);
        if let Some(caller) = &*runs.line.caller() {
            caller.look_again();
        }
        *shared = None;
    }
}

/// Whether the handle is for a surface that programs can share. Nothing else may get into the copier as one.
pub fn check_surface(handle: BorrowedHandle<'_>, kernel: Kernel) -> io::Result<()> {
    let name = type_of(handle)?;
    // The stand-in shares memory, and a test Windows' own renderer's surfaces.
    let is_one = name == "DxgkSharedResource" || (kernel == Kernel::StandIn && name == "Section");
    if is_one { Ok(()) } else { Err(io::Error::other(format!("a {name} is no surface"))) }
}

/// The process of a program, which asks.
struct Its {
    common: Arc<Common>,
    program: ProgramId,
    process: OwnedHandle,
    to: Sender<Out>,
}

impl Its {
    fn send(&self, word: Word) {
        // If it's gone nobody misses this.
        let _ = self.to.send(Out::Copier(word));
    }
}

impl Asker for Its {
    fn buffer(&self, section: BorrowedHandle<'_>, bytes: u64) {
        match given_to(self.process.as_handle(), section, Some(FILE_MAP_READ)) {
            Ok(handle) => self.send(Word::Buffer { handle, bytes }),
            Err(e) => self.common.log.say(self.program, format_args!("it gets no pictures: {e}")),
        }
    }

    fn answer(&self, word: Word) {
        self.send(word);
    }
}

/// All of one guest.
struct Guests(Arc<Common>);

impl Owner for Guests {
    fn now(&self, state: State) {
        self.0.log.say(ProgramId::KERNEL, &state);
        if let State::Ended { at_work, .. } = state {
            self.0.is_copier_over.store(true, Ordering::SeqCst);
            if at_work {
                self.0.brake.work_failed(Instant::now());
            }
        }
    }

    fn is_over(&self) -> bool {
        self.0.is_copier_over.load(Ordering::SeqCst)
    }
}

/// Has it started by the process that starts the programs, which decides what it is and how it's jailed.
struct ByStarter {
    common: Arc<Common>,
    line: Arc<InLine>,
}

/// Dropping it ends the process and waits for that.
struct Running {
    process: Arc<Process>,
    common: Arc<Common>,
}

impl Place for ByStarter {
    type Process = Running;

    fn start(&self) -> io::Result<(Running, Pipes)> {
        let (common, line) = (&self.common, &self.line);
        let not_now = |why: String| io::Error::new(ErrorKind::WouldBlock, why);
        // It waits in the line with the programs, where it can still be told that nobody wants it any more.
        let place = common.starts.place().ok_or_else(|| not_now("too many programs wait for that".into()))?;
        *line.caller() = Some(place.caller());
        let turn = place.turn(|| !line.is_over.load(Ordering::Relaxed) && !common.brake.is_on());
        let turn = turn.ok_or_else(|| not_now("nobody wants it any more".into()))?;
        let started = common.starter.start_copier().map_err(|e| match e.kind() {
            // Nobody counts the card's resets just now, or the PC has too much to do. The card has no part in either.
            ErrorKind::NotFound | ErrorKind::TimedOut => not_now(e.to_string()),
            _ => e,
        })?;
        drop(turn);
        let Started { process, to, from, errors } = started;
        // From here on it ends if anything goes wrong.
        let running = Running { process: Arc::new(process), common: Arc::clone(common) };
        let log = Arc::clone(&common.log);
        let say = move |line: &str| log.say(ProgramId::KERNEL, format_args!("its screen's copier: {line}"));
        thread::Builder::new().name("gpu-copier-log".into()).spawn(move || each_line(errors, say))?;
        let (process, common) = (Arc::clone(&running.process), Arc::clone(common));
        let watch = move || look_after(&process, &common);
        thread::Builder::new().name("gpu-copier-watch".into()).spawn(watch)?;
        let (to, from): (Box<dyn Write + Send>, Box<dyn Read + Send>) = (Box::new(to), Box::new(from));
        Ok((running, (to, from)))
    }
}

/// Ends it if it has more than it can have a use for, until it has ended. It handles the guest's data, so it has
/// limits like a program's process.
fn look_after(process: &Process, common: &Common) {
    let say = |what: String| {
        common.log.say(ProgramId::KERNEL, format_args!("the process that copies the screen {what}"));
    };
    let mut without = [0; 2];
    while !process.ends_within(LOOK_EVERY) {
        let seen = outside::of_process(process.as_handle());
        let card = common.starter.memory_of(process.number()).flatten();
        let kinds =
            [(card.is_some(), "of the card's memory"), (seen.is_ok(), "of the PC's memory and handles")];
        for (looks, (is_known, what)) in without.iter_mut().zip(kinds) {
            *looks = if is_known { 0 } else { *looks + 1 };
            if *looks == LOOKS_WITHOUT {
                say(format!("has no number from Windows for what it has {what}"));
            }
        }
        // What isn't known doesn't keep the rest from being looked at.
        let seen = Seen { card: card.unwrap_or(0), ..seen.unwrap_or_default() };
        if let Some(why) = has_too_much(&seen) {
            say(format!("is ended, as it has {why}"));
            return process.kill();
        }
    }
}

/// How much of what it has, and how much it may have.
fn has_too_much(seen: &Seen) -> Option<String> {
    [
        (seen.card, MOST_MEMORY, "bytes of memory for the card"),
        (seen.sections, MOST_MEMORY, "bytes of the PC's memory in sections"),
        (seen.handles, MOST_HANDLES, "handles"),
    ]
    .into_iter()
    .find_map(|(has, most, what)| (has > most).then(|| format!("{has:#x} {what} and may have {most:#x}")))
}

impl host::Process for Running {
    fn give_surface(&self, surface: BorrowedHandle<'_>) -> io::Result<u64> {
        self.process.give(surface, None)
    }

    fn give_buffer(&self, section: BorrowedHandle<'_>) -> io::Result<u64> {
        self.process.give(section, Some(FILE_MAP_READ | FILE_MAP_WRITE))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.process.kill();
        // It can be in the middle of a call into the card's driver, which Windows waits for. No other can start until
        // it's gone.
        if !self.process.ends_within(PATIENCE) {
            self.common.log.say(ProgramId::KERNEL, "the process that copies the screen can't be ended");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_may_have_so_much_and_no_more() {
        let most = Seen { card: MOST_MEMORY, sections: MOST_MEMORY, handles: MOST_HANDLES, pc: u64::MAX };
        assert_eq!(has_too_much(&most), None);
        for more in [Seen { card: MOST_MEMORY + 1, ..most }, Seen { sections: MOST_MEMORY + 1, ..most }] {
            let why = has_too_much(&more).unwrap();
            assert!(why.starts_with("0x100000001 bytes") && why.ends_with("may have 0x100000000"), "{why}");
        }
        let handles = Seen { handles: MOST_HANDLES + 1, ..most };
        assert_eq!(has_too_much(&handles).unwrap(), "0x10001 handles and may have 0x10000");
    }
}
