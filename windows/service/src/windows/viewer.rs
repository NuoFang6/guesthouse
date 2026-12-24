//! A machine's screen in Guesthouse's own viewer: the service connects the guest's screen socket
//! (a Linux guest's presenter or a Windows guest's display driver, on `wire::GUEST_PORT`) and a
//! Windows guest's session helper (`wire::SESSION_PORT`), then starts `guesthouse-viewer.exe`,
//! which is beside the service, in the user's session with the rights it needs and no more
//! ([`super::session`]), and hands it the sockets, as it may not connect to a VM itself.
//!
//! A guest that's still starting doesn't answer yet: a Linux guest's presenter starts late in its
//! boot, a Windows guest's display driver once Windows is up, and its helper only once someone
//! has signed in. So the viewer opens with
//! what answered, says it's waiting, and the service keeps trying the rest and hands each socket
//! over as it answers, until the viewer closes or [`KEEP_TRYING`] has passed.
//!
//! A machine on Guesthouse's own VMM has no such sockets. Nobody but the service may open the pipes of its VMM,
//! which is in a container, so the service opens them for the viewer, and gives it the memory with the guest's
//! pictures to read. The VMM shows the picture to the last viewer that came, so nothing takes it from a window that is open or
//! opening, and a window ends what has it ([`super::shown`]). A guest that restarts can get another VMM with pipes and
//! memory of its own, which the viewer is given then ([`follow`]), so the window stays.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use guesthouse_frames_core::wire::{GUEST_PORT, SESSION_PORT};
use guesthouse_hcs::handles::{Rights, give};
use guesthouse_hcs::hvsock::handoff::{Handoff, OwnVmm};
use guesthouse_hcs::hvsock::{HvStream, parse_guid};
use guesthouse_hcs::named_pipe::has_place;
use guesthouse_hcs::serial::{OpenError, SerialPort, Server};
use guesthouse_hcs::system::ComputeSystem;
use guesthouse_host_windows::windows::native_vmm::{Now, Reach, Run, Running};

use super::session::{self, Viewer};
use super::shown::{Begun, By, Shown};

#[cfg(test)]
mod tests;

/// The viewer's program, beside the service's.
const VIEWER: &str = "guesthouse-viewer.exe";
/// Has it save one picture, and show and take nothing.
const SNAPSHOT: &str = "--snapshot";
/// How long the guest's screen may take to answer. A guest without one doesn't answer at all.
const SCREEN_PATIENCE: Duration = Duration::from_secs(3);
/// How long a Windows guest's helper may take; a Linux guest has none.
const HELPER_PATIENCE: Duration = Duration::from_millis(500);
/// How long after the viewer opens the service keeps trying a socket that didn't answer: a slow
/// first boot with a desktop, or someone signing in a while after.
const KEEP_TRYING: Duration = Duration::from_secs(60 * 60);
/// How long a pipe of the VMM's that isn't there yet, or whose places are all taken, is tried.
const PLACE_PATIENCE: Duration = Duration::from_secs(5);
/// The pause between those tries, and between two looks at whether a machine has another VMM.
const A_MOMENT: Duration = Duration::from_millis(200);
/// The pause between tries, which is also how soon the service notices the viewer has closed.
const BETWEEN_TRIES: Duration = Duration::from_secs(1);
/// How long the service keeps its own copies of the sockets: the viewer makes its copies as it
/// is given them, and a socket handed over closes if every copy has gone before then.
const KEPT: Duration = Duration::from_secs(30);

/// Those started from here. On Hyper-V only a window is among them, as each has the screen for itself there.
pub(super) static SHOWN: Shown = Shown::new();
static LAST_SNAPSHOT: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

/// A running machine, as its viewer needs it.
#[derive(Clone, Copy)]
pub struct Machine<'a> {
    /// What HCS knows it by.
    pub id: &'a str,
    pub name: &'a str,
    /// Only a Windows guest has a session helper.
    pub linux: bool,
    /// What there is of it when it isn't one of HCS's.
    pub own_vmm: Option<&'a Native>,
}

/// A machine on Guesthouse's own VMM.
pub struct Native {
    /// Where its VMM is reached now.
    pub reach: Reach,
    /// A window stays for this run of the machine, and no longer.
    pub run: Run,
    /// Knows where the run's next VMM is.
    pub running: Arc<Running>,
}

/// Shows `machine` in a viewer of its own, titled by its name, even when the guest's screen hasn't answered
/// yet, which it gets once it does.
pub fn open(machine: Machine, card: Option<&str>) -> Result<(), String> {
    let mut args = Vec::new();
    push_card_arg(&mut args, card);
    let begun = SHOWN.begin(machine.name, By::Window, machine.own_vmm.is_some());
    let begun = begun.map_err(|_| format!("{}'s screen is open already.", machine.name))?;
    open_with_args(machine, &args, Some(&begun))
}

/// Saves a one-shot preview JPEG of `machine` when no live viewer window is open for it.
pub fn capture_preview(machine: Machine, card: Option<&str>) -> Result<(), String> {
    let name = machine.name;
    let alone = machine.own_vmm.is_some();
    let Ok(begun) = SHOWN.begin(name, By::Preview, alone) else { return Ok(()) };
    {
        let mut guard = LAST_SNAPSHOT.lock().unwrap();
        let map = guard.get_or_insert_with(HashMap::new);
        if map.get(name).is_some_and(|t| t.elapsed() < Duration::from_secs(6)) {
            return Ok(());
        }
        map.insert(name.to_owned(), Instant::now());
    }
    let mut args = vec![SNAPSHOT];
    push_card_arg(&mut args, card);
    open_with_args(machine, &args, alone.then_some(&begun))
}

pub(super) fn push_card_arg<'a>(args: &mut Vec<&'a str>, card: Option<&'a str>) {
    if let Some(card) = card.map(str::trim).filter(|c| !c.is_empty() && !c.contains('"')) {
        args.push("--card");
        args.push(card);
    }
}

/// Starts the viewer, and tells `begun` of it before it runs.
pub(super) fn open_with_args(machine: Machine, args: &[&str], begun: Option<&Begun>) -> Result<(), String> {
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(VIEWER)))
        .filter(|program| program.is_file())
        .ok_or_else(|| format!("Guesthouse's viewer ({VIEWER}) isn't beside the service."))?;
    let Machine { id, name, linux, own_vmm } = machine;
    if let Some(Native { reach, run, running }) = own_vmm {
        let only_looks = args.contains(&SNAPSHOT);
        let viewer = session::start_viewer(&program, args, |pid| {
            begun.map_or(Ok(()), |begun| begun.started(pid))?;
            Ok(own_handoff(name, reach, pid, only_looks)?.record())
        })?;
        // For one picture nothing more will come, so its input closes as this returns.
        if !only_looks {
            let (name, shown) = (name.to_owned(), reach.pipes.frames.clone());
            let (run, running) = (run.clone(), Arc::clone(running));
            std::thread::spawn(move || {
                let open = |reach: &Reach| OpenVmm::open(&name, reach, false);
                let give = |vmm: OpenVmm| -> Result<(), String> {
                    viewer.give(&vmm.put_into(&name, viewer.pid)?.record())?;
                    super::log(&format!("{name}'s viewer: the machine's next VMM was handed over"));
                    Ok(())
                };
                let log = |error: &str| super::log(&format!("{name}'s viewer: {error}"));
                follow(shown, || viewer.ended_within(A_MOMENT), || running.now(&run), open, give, log);
            });
        }
        return Ok(());
    }
    let machine = ComputeSystem::open(id).ok_or_else(|| format!("{name} isn't running."))?;
    let properties =
        machine.properties().map_err(|error| format!("{name}'s runtime ID can't be read: {error}"))?;
    let vm = parse_guid(&properties.runtime_id)
        .ok_or_else(|| format!("HCS gave {name} the runtime ID {:?}.", properties.runtime_id))?;
    let screen = HvStream::connect(vm, GUEST_PORT, SCREEN_PATIENCE).ok();
    let helper = HvStream::connect(vm, SESSION_PORT, HELPER_PATIENCE).ok();
    let first = (screen.clone(), helper.clone());
    let name_owned = name.to_owned();
    let viewer = session::start_viewer(&program, args, |pid| {
        begun.map_or(Ok(()), |begun| begun.started(pid))?;
        Ok(handoff(vm, &name_owned, pid, first.0.as_ref(), first.1.as_ref())?.record())
    })?;
    let name = name.to_owned();
    let wants_helper = !linux;
    std::thread::spawn(move || keep_trying(&viewer, vm, &name, screen, helper, wants_helper));
    Ok(())
}

/// Gives a viewer each next VMM of its machine, whose pictures come from the pipe `shown` at first, until the viewer
/// has `ended`, which takes a moment to say, or the machine's run has. The viewer's input closes then, and that tells
/// it that nothing more will come. A VMM that can't be opened yet is tried again, and why goes to `log` once. A viewer
/// that can't be given one gets no other.
pub(crate) fn follow<T>(
    mut shown: String,
    ended: impl Fn() -> bool,
    now: impl Fn() -> Now,
    open: impl Fn(&Reach) -> Result<T, String>,
    give: impl Fn(T) -> Result<(), String>,
    log: impl Fn(&str),
) {
    let mut why = None;
    while !ended() {
        let reach = match now() {
            // Its name is another for each VMM.
            Now::Runs(reach) if reach.pipes.frames != shown => reach,
            Now::Runs(_) | Now::Waits => continue,
            Now::Gone => return,
        };
        match open(&reach) {
            Ok(vmm) => {
                if let Err(error) = give(vmm) {
                    return log(&error);
                }
                (shown, why) = (reach.pipes.frames, None);
            }
            Err(error) if why.as_ref() != Some(&error) => {
                log(&error);
                why = Some(error);
            }
            Err(_) => {}
        }
    }
}

/// The record for the viewer of the machine `name` that Guesthouse's own VMM runs, which is process `pid`. What
/// it needs is put into that process, and one that `only_looks` gets no way to type.
pub fn own_handoff(name: &str, reach: &Reach, pid: u32, only_looks: bool) -> Result<Handoff, String> {
    OpenVmm::open(name, reach, only_looks)?.put_into(name, pid)
}

/// What a viewer needs of a VMM, before any of it is in the viewer.
pub(crate) enum OpenVmm {
    /// The viewer opens this one's pipes itself.
    Named(OwnVmm),
    Open {
        frames: SerialPort,
        input: Option<SerialPort>,
        memory: Arc<OwnedHandle>,
    },
}

impl OpenVmm {
    /// Waits up to [`PLACE_PATIENCE`] for the VMM's pipes.
    pub(crate) fn open(name: &str, reach: &Reach, only_looks: bool) -> Result<Self, String> {
        let Reach { pipes, process, memory } = reach;
        let end = Instant::now() + PLACE_PATIENCE;
        // Its VMM puts the pictures into the process that opened the pipe, and that one doesn't wait for a VMM that
        // has just started.
        let Some(memory) = memory else {
            while !has_place(&pipes.frames) {
                if Instant::now() >= end {
                    return Err(format!("{name}'s screen: its VMM has no place for a viewer."));
                }
                std::thread::sleep(A_MOMENT);
            }
            let (frames, input) = (pipes.frames.clone(), pipes.input.clone());
            return Ok(Self::Named(OwnVmm::Named { process: *process, frames, input }));
        };
        let open = |pipe: &str, what: &str| loop {
            match SerialPort::open_by(pipe, &[Server::Process(*process)], end) {
                // One that has just started makes its machine first.
                Err(OpenError::Io(error)) if error.kind() == ErrorKind::NotFound && Instant::now() < end => {
                    std::thread::sleep(A_MOMENT);
                }
                opened => return opened.map_err(|error| format!("{name}'s {what}: {error}")),
            }
        };
        let frames = open(&pipes.frames, "screen")?;
        let input = (!only_looks).then(|| open(&pipes.input, "keyboard and pointer")).transpose()?;
        Ok(Self::Open { frames, input, memory: Arc::clone(memory) })
    }

    /// Puts it into the viewer of process `pid`, where it stays open until that ends. So it's done once for a VMM.
    pub(crate) fn put_into(self, name: &str, pid: u32) -> Result<Handoff, String> {
        let own_vmm = match self {
            Self::Named(named) => named,
            Self::Open { frames, input, memory } => {
                let put = |handle: BorrowedHandle, rights, what: &str| {
                    give(handle, pid, rights).map_err(|error| format!("{name}'s {what}: {error}"))
                };
                let input = input
                    .as_ref()
                    .map(|input| put(input.as_handle(), Rights::Same, "keyboard and pointer"))
                    .transpose()?;
                let memory = put(memory.as_handle(), Rights::Read, "pictures")?;
                OwnVmm::Open { frames: put(frames.as_handle(), Rights::Same, "screen")?, input, memory }
            }
        };
        Ok(Handoff { vm: 0, name: name.to_owned(), screen: None, helper: None, own_vmm: Some(own_vmm) })
    }
}

/// The record for the viewer of process `pid`, with the sockets given shared with it.
fn handoff(
    vm: u128,
    name: &str,
    pid: u32,
    screen: Option<&HvStream>,
    helper: Option<&HvStream>,
) -> Result<Handoff, String> {
    let shared =
        |stream: &HvStream| stream.share_with(pid).map_err(|error| format!("handing a socket over: {error}"));
    Ok(Handoff {
        vm,
        name: name.to_owned(),
        screen: screen.map(shared).transpose()?,
        helper: helper.map(shared).transpose()?,
        own_vmm: None,
    })
}

/// One try of the guest's `port`. Why it didn't answer goes in the log when the reason is a new
/// one (kept in `why`), so a guest that never answers says what stood in the way, once.
fn tried(name: &str, what: &str, port: u32, vm: u128, why: &mut Option<i32>) -> Option<HvStream> {
    match HvStream::connect(vm, port, HELPER_PATIENCE) {
        Ok(stream) => Some(stream),
        Err(error) => {
            let code = error.raw_os_error().unwrap_or(-1);
            if why.replace(code) != Some(code) {
                super::log(&format!("{name}'s viewer: the guest's {what} doesn't answer yet: {error}"));
            }
            None
        }
    }
}

/// Tries the sockets that didn't answer until each has or the viewer has closed, handing each to
/// the viewer as it answers, and keeps every socket given for [`KEPT`] after it went. Only a
/// Windows guest has a helper (`wants_helper`).
fn keep_trying(
    viewer: &Viewer,
    vm: u128,
    name: &str,
    screen: Option<HvStream>,
    helper: Option<HvStream>,
    wants_helper: bool,
) {
    let started = Instant::now();
    let mut kept: Vec<(Instant, HvStream)> =
        [screen.clone(), helper.clone()].into_iter().flatten().map(|stream| (started, stream)).collect();
    let (mut has_screen, mut has_helper) = (screen.is_some(), helper.is_some() || !wants_helper);
    let mut why = [None, None];
    while !(has_screen && has_helper) && started.elapsed() < KEEP_TRYING {
        if viewer.ended_within(BETWEEN_TRIES) {
            break;
        }
        kept.retain(|(given, _)| given.elapsed() < KEPT);
        let screen = (!has_screen).then(|| tried(name, "screen", GUEST_PORT, vm, &mut why[0])).flatten();
        let helper =
            (!has_helper).then(|| tried(name, "session helper", SESSION_PORT, vm, &mut why[1])).flatten();
        if screen.is_none() && helper.is_none() {
            continue;
        }
        let given = handoff(vm, name, viewer.pid, screen.as_ref(), helper.as_ref())
            .and_then(|record| viewer.give(&record.record()));
        let what = match (&screen, &helper) {
            (Some(_), Some(_)) => "screen and session helper",
            (Some(_), None) => "screen",
            _ => "session helper",
        };
        super::log(&format!(
            "{name}'s viewer: the guest's {what} answered after {:.0?}: {}",
            started.elapsed(),
            given.as_ref().map_or_else(String::as_str, |()| "handed over")
        ));
        if given.is_err() {
            break;
        }
        has_screen |= screen.is_some();
        has_helper |= helper.is_some();
        kept.extend([screen, helper].into_iter().flatten().map(|stream| (Instant::now(), stream)));
    }
    // The viewer's input closes when `viewer` goes: nothing more will come.
    if let Some(last) = kept.iter().map(|(given, _)| *given).max() {
        while last.elapsed() < KEPT && !viewer.ended_within(BETWEEN_TRIES) {}
    }
}
