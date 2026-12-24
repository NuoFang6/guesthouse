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
//! pictures to read. A window, an MCP client and a preview can have the picture at the same time
//! ([`super::shown`]). The VMM takes the keyboard and the pointer from one of them at a time, first of all
//! from the window that the person is in.

use std::collections::HashMap;
use std::os::windows::io::AsHandle;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use guesthouse_frames_core::wire::{GUEST_PORT, SESSION_PORT};
use guesthouse_hcs::handles::{Rights, give};
use guesthouse_hcs::hvsock::handoff::{Handoff, OwnVmm};
use guesthouse_hcs::hvsock::{HvStream, parse_guid};
use guesthouse_hcs::serial::{SerialPort, Server};
use guesthouse_hcs::system::ComputeSystem;
use guesthouse_host_windows::windows::native_vmm::Reach;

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
/// How long a pipe of the VMM's whose places are all taken is tried.
const PLACE_PATIENCE: Duration = Duration::from_secs(5);
/// How long the clipboard's is tried, which a window can do without. The last window's place there is free
/// within a second or so.
const CLIPBOARD_PATIENCE: Duration = Duration::from_secs(3);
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
    /// Where it's reached when it isn't one of HCS's.
    pub own_vmm: Option<&'a Reach>,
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

/// Saves a one-shot preview JPEG of `machine`. On Hyper-V only when no live viewer window is open for it.
pub fn capture_preview(machine: Machine, card: Option<&str>) -> Result<(), String> {
    let name = machine.name;
    let own_vmm = machine.own_vmm.is_some();
    let Ok(begun) = SHOWN.begin(name, By::Preview, own_vmm) else { return Ok(()) };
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
    open_with_args(machine, &args, own_vmm.then_some(&begun))
}

pub(super) fn push_card_arg<'a>(args: &mut Vec<&'a str>, card: Option<&'a str>) {
    if let Some(card) = card.map(str::trim).filter(|c| !c.is_empty() && !c.contains('"')) {
        args.push("--card");
        args.push(card);
    }
}

/// What a viewer of a machine on Guesthouse's own VMM is given beside the pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gets {
    /// It only looks.
    Nothing,
    /// The keyboard and the pointer.
    Input,
    /// And the way to copy and paste, which is for a person's window alone.
    InputAndClipboard,
}

impl Gets {
    fn by(args: &[&str], linux: bool) -> Self {
        if args.contains(&SNAPSHOT) {
            Self::Nothing
        } else if linux && !args.contains(&super::mcp_screen::MCP_PIPE) {
            Self::InputAndClipboard
        } else {
            Self::Input
        }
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
    if let Some(reach) = own_vmm {
        let gets = Gets::by(args, linux);
        let mut input = None;
        let viewer = session::start_viewer(&program, args, |pid| {
            begun.map_or(Ok(()), |begun| begun.started(pid))?;
            let (handoff, port) = own_handoff(name, reach, pid, gets)?;
            input = port;
            Ok(handoff.record())
        })?;
        // Without one nothing more will come, so its input closes as this returns.
        if let Some(input) = input {
            let (name, pipe, process) = (name.to_owned(), reach.pipes.input.clone(), reach.process);
            std::thread::spawn(move || keep_input(&viewer, &name, &pipe, process, input));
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

/// Opens a pipe of the VMM that is this process, and puts it into the viewer's, `pid`. The number there comes with
/// it.
fn give_pipe(pipe: &str, process: u32, pid: u32) -> Result<(SerialPort, u64), String> {
    let end = Instant::now() + PLACE_PATIENCE;
    let port =
        SerialPort::open_by(pipe, &[Server::Process(process)], end).map_err(|error| error.to_string())?;
    let given = give(port.as_handle(), pid, Rights::Same).map_err(|error| error.to_string())?;
    Ok((port, given))
}

/// Has the viewer go on with another pipe for its input each time that the VMM has let go of it, until one of the
/// two has gone. `port` is this side's copy of the pipe, which only tells when that is.
fn keep_input(viewer: &Viewer, name: &str, pipe: &str, process: u32, port: SerialPort) {
    go_on_with_others(
        name,
        port,
        || viewer.ended_within(BETWEEN_TRIES),
        SerialPort::has_ended,
        || give_pipe(pipe, process, viewer.pid),
        |given| {
            let own_vmm = Some(OwnVmm::Input(given));
            let handoff = Handoff { vm: 0, name: name.to_owned(), screen: None, helper: None, own_vmm };
            viewer.give(&handoff.record())
        },
    );
}

/// [`keep_input`] with a pipe `P` and what is done with it. `open` is tried again for as long as [`KEEP_TRYING`], as
/// the VMM's places may only be taken for now. `tell` isn't: the pipe is in the viewer by then and stays there, so
/// each further try would take another place.
fn go_on_with_others<P>(
    name: &str,
    mut port: P,
    mut viewer_ended: impl FnMut() -> bool,
    has_ended: impl Fn(&P) -> bool,
    mut open: impl FnMut() -> Result<(P, u64), String>,
    mut tell: impl FnMut(u64) -> Result<(), String>,
) {
    let mut without: Option<Instant> = None;
    while !viewer_ended() {
        if without.is_none() && !has_ended(&port) {
            continue;
        }
        let (another, given) = match open() {
            Ok(opened) => opened,
            Err(error) => {
                if without.is_none() {
                    super::log(&format!("{name}'s viewer has no keyboard and pointer: {error}"));
                }
                if without.get_or_insert_with(Instant::now).elapsed() >= KEEP_TRYING {
                    return;
                }
                continue;
            }
        };
        if let Err(error) = tell(given) {
            super::log(&format!("{name}'s viewer has no keyboard and pointer any more: {error}"));
            return;
        }
        (port, without) = (another, None);
        super::log(&format!(
            "{name}'s viewer: the VMM let go of its keyboard and pointer, and has them again"
        ));
    }
}

/// The record for the viewer of the machine `name` that Guesthouse's own VMM runs, which is process `pid`. What
/// it `gets` is put into that process. A copy of the pipe for the input comes with it, if this opened that.
pub fn own_handoff(
    name: &str,
    reach: &Reach,
    pid: u32,
    gets: Gets,
) -> Result<(Handoff, Option<SerialPort>), String> {
    let Reach { pipes, process, memory, machine, .. } = reach;
    let mut kept = None;
    let own_vmm = match memory {
        // Its VMM puts the pictures into the process that opened the pipe.
        None => {
            let (frames, input) = (pipes.frames.clone(), pipes.input.clone());
            OwnVmm::Named { process: *process, frames, input }
        }
        Some(memory) => {
            let failed = |what: &str, error: String| format!("{name}'s {what}: {error}");
            let open =
                |pipe: &str, what: &str| give_pipe(pipe, *process, pid).map_err(|error| failed(what, error));
            // The viewer has the only one of these, so the VMM knows at once when it goes.
            let (_, frames) = open(&pipes.frames, "screen")?;
            let input =
                (gets != Gets::Nothing).then(|| open(&pipes.input, "keyboard and pointer")).transpose()?;
            let input = input.map(|(port, given)| {
                kept = Some(port);
                given
            });
            let memory = give(memory.as_handle(), pid, Rights::Read)
                .map_err(|error| failed("pictures", error.to_string()))?;
            // Last, as only this may fail and leave a window that works. The VMM makes its pipe after the others.
            let clipboard = (gets == Gets::InputAndClipboard)
                .then(|| {
                    let (server, end) = ([Server::Process(*process)], Instant::now() + CLIPBOARD_PATIENCE);
                    SerialPort::open_once_there(&pipes.clipboard, &server, end)
                        .map_err(|error| error.to_string())
                        .and_then(|port| give(port.as_handle(), pid, Rights::Same).map_err(|e| e.to_string()))
                        .map_err(|error| failed("clipboard", error))
                })
                .and_then(|opened| opened.inspect_err(|error| super::log(error)).ok());
            OwnVmm::Open { frames, input, memory, clipboard, machine: machine.map(|machine| machine.0) }
        }
    };
    let own_vmm = Some(own_vmm);
    Ok((Handoff { vm: 0, name: name.to_owned(), screen: None, helper: None, own_vmm }, kept))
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
