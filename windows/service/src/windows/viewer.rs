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
//! from the window that the person is in. It can let go of a viewer's pipe for these, and a guest that restarts can get
//! another VMM with pipes and memory of its own. The viewer is given the next one of either ([`follow`]), so it stays.
//! An MCP client's viewer also gets a way to the screen helper in a Windows guest, through the service
//! ([`super::to_helper`]).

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

use super::mcp_screen::MCP_PIPE;
use super::session::{self, Viewer};
use super::shown::{Begun, By, Shown};
use super::to_helper;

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
    /// And the way to a Windows guest's screen helper, which is for an MCP client's viewer.
    InputAndHelper,
    /// And the way to copy and paste, which is for a person's window alone.
    InputAndClipboard,
}

impl Gets {
    fn by(args: &[&str], linux: bool) -> Self {
        if args.contains(&SNAPSHOT) {
            Self::Nothing
        } else if args.contains(&MCP_PIPE) {
            Self::InputAndHelper
        } else if linux {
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
    if let Some(Native { reach, run, running }) = own_vmm {
        let gets = Gets::by(args, linux);
        let mut input = None;
        let viewer = session::start_viewer(&program, args, |pid| {
            begun.map_or(Ok(()), |begun| begun.started(pid))?;
            let (handoff, port) = own_handoff(name, reach, pid, gets)?;
            input = port;
            Ok(handoff.record())
        })?;
        // For one picture nothing more will come, so its input closes as this returns.
        if gets != Gets::Nothing {
            let (run, running, shown) = (run.clone(), Arc::clone(running), reach.pipes.frames.clone());
            let window = OfMachine { viewer, name: name.to_owned(), gets, run, running };
            std::thread::spawn(move || follow(&window, shown, input));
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

/// A viewer that stays while its machine runs, and what [`follow`] needs of it.
pub(crate) trait Window {
    /// What a VMM has for it, before any of it is in the viewer.
    type Vmm;
    /// This side's copy of the pipe that the viewer types into. It only tells when the VMM has let go of that.
    type Input;

    /// Whether the viewer has closed, which takes a moment to say.
    fn has_closed(&self) -> bool;
    fn now(&self) -> Now;
    fn open(&self, reach: &Reach) -> Result<Self::Vmm, String>;
    /// The input comes back, if this side opened that.
    fn give(&self, vmm: Self::Vmm) -> Result<Option<Self::Input>, String>;
    fn has_ended(&self, input: &Self::Input) -> bool;
    fn open_input(&self, reach: &Reach) -> Result<Self::Input, String>;
    fn give_input(&self, input: &Self::Input) -> Result<(), String>;
    fn log(&self, what: &str);
}

/// Gives a viewer each next VMM of its machine, and another pipe for its input each time that the VMM has let go of the
/// last, until the viewer has closed or the machine's run is over. It has the pictures of the pipe `shown` at first, and
/// `input` is this side's copy of the other. The viewer's own input closes at the end, and that tells it that nothing
/// more will come.
///
/// What can't be opened is tried again, as a VMM may have only just started and its places may only be taken for now.
/// What can't be given isn't: it may be in the viewer by then and stay there, so each further try would take another
/// place.
pub(crate) fn follow<W: Window>(window: &W, mut shown: String, mut input: Option<W::Input>) {
    let mut why = None;
    // Since when it has been without an input, and how often another was tried.
    let mut without: Option<(Instant, u32)> = None;
    while !window.has_closed() {
        let reach = match window.now() {
            Now::Runs(reach) => reach,
            Now::Waits => continue,
            Now::Gone => return,
        };
        // Its name is another for each VMM.
        if reach.pipes.frames != shown {
            match window.open(&reach).map(|vmm| window.give(vmm)) {
                Ok(Ok(its_input)) => {
                    (shown, input) = (reach.pipes.frames, its_input);
                    (why, without) = (None, None);
                }
                Ok(Err(error)) => return window.log(&error),
                Err(error) if why.as_ref() != Some(&error) => {
                    window.log(&error);
                    why = Some(error);
                }
                Err(_) => {}
            }
            continue;
        }
        if without.is_none() && !input.as_ref().is_some_and(|input| window.has_ended(input)) {
            continue;
        }
        match window.open_input(&reach) {
            Ok(another) => {
                if let Err(error) = window.give_input(&another) {
                    return window.log(&format!("it has no keyboard and pointer any more: {error}"));
                }
                (input, without) = (Some(another), None);
                window.log("the VMM let go of its keyboard and pointer, and has them again");
            }
            Err(error) => {
                let (since, tries) = without.get_or_insert_with(|| (Instant::now(), 0));
                *tries += 1;
                // A VMM that ends lets go of it too, and that is known a moment later.
                if *tries == 2 {
                    window.log(&format!("it has no keyboard and pointer: {error}"));
                }
                if since.elapsed() >= KEEP_TRYING {
                    (input, without) = (None, None);
                }
            }
        }
    }
}

/// The viewer of a machine on Guesthouse's own VMM.
struct OfMachine {
    viewer: Viewer,
    name: String,
    gets: Gets,
    run: Run,
    running: Arc<Running>,
}

impl Window for OfMachine {
    type Vmm = OpenVmm;
    type Input = SerialPort;

    fn has_closed(&self) -> bool {
        self.viewer.ended_within(A_MOMENT)
    }

    fn now(&self) -> Now {
        self.running.now(&self.run)
    }

    fn open(&self, reach: &Reach) -> Result<OpenVmm, String> {
        OpenVmm::open(&self.name, reach, self.gets)
    }

    fn give(&self, vmm: OpenVmm) -> Result<Option<SerialPort>, String> {
        let (handoff, input) = vmm.put_into(&self.name, self.viewer.pid)?;
        self.viewer.give(&handoff.record())?;
        self.log("the machine's next VMM was handed over");
        Ok(input)
    }

    fn has_ended(&self, input: &SerialPort) -> bool {
        input.has_ended()
    }

    fn open_input(&self, reach: &Reach) -> Result<SerialPort, String> {
        let (server, end) = ([Server::Process(reach.process)], Instant::now() + PLACE_PATIENCE);
        SerialPort::open_by(&reach.pipes.input, &server, end).map_err(|error| error.to_string())
    }

    fn give_input(&self, input: &SerialPort) -> Result<(), String> {
        let given =
            give(input.as_handle(), self.viewer.pid, Rights::Same).map_err(|error| error.to_string())?;
        self.viewer.give(&own_record(&self.name, OwnVmm::Input(given)).record())
    }

    fn log(&self, what: &str) {
        super::log(&format!("{}'s viewer: {what}", self.name));
    }
}

/// The record for the viewer of the machine `name` that Guesthouse's own VMM runs, which is process `pid`. What
/// it `gets` is put into that process. A copy of the pipe for the input comes with it, if this opened that.
///
/// An MCP client's viewer gets the way to the screen helper too. It leads to each next VMM's guest as well, and the
/// helper serves one connection at a time, so no later record has another.
pub fn own_handoff(
    name: &str,
    reach: &Reach,
    pid: u32,
    gets: Gets,
) -> Result<(Handoff, Option<SerialPort>), String> {
    let (mut handoff, input) = OpenVmm::open(name, reach, gets)?.put_into(name, pid)?;
    if let Some(OwnVmm::Open { helper: its, .. }) = &mut handoff.own_vmm
        && let Some(helper) = reach.helper.as_ref().filter(|_| gets == Gets::InputAndHelper)
    {
        // Without it, all but the clipboard works.
        *its = to_helper::start(helper.clone(), pid)
            .inspect_err(|error| super::log(&format!("{name}'s way to its screen helper: {error}")))
            .ok();
    }
    Ok((handoff, input))
}

fn own_record(name: &str, own_vmm: OwnVmm) -> Handoff {
    Handoff { vm: 0, name: name.to_owned(), screen: None, helper: None, own_vmm: Some(own_vmm) }
}

/// What a viewer needs of a VMM, before any of it is in the viewer.
pub(crate) enum OpenVmm {
    /// The viewer opens this one's pipes itself.
    Named(OwnVmm),
    Open {
        frames: SerialPort,
        input: Option<SerialPort>,
        memory: Arc<OwnedHandle>,
        clipboard: Option<SerialPort>,
        machine: Option<u128>,
    },
}

impl OpenVmm {
    /// Waits up to [`PLACE_PATIENCE`] for the VMM's pipes.
    pub(crate) fn open(name: &str, reach: &Reach, gets: Gets) -> Result<Self, String> {
        let Reach { pipes, process, memory, machine, .. } = reach;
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
        let input =
            (gets != Gets::Nothing).then(|| open(&pipes.input, "keyboard and pointer")).transpose()?;
        // Last, as only this may fail and leave a window that works. The VMM makes its pipe after the others.
        let clipboard = (gets == Gets::InputAndClipboard).then(|| {
            let end = Instant::now() + CLIPBOARD_PATIENCE;
            SerialPort::open_once_there(&pipes.clipboard, &[Server::Process(*process)], end)
        });
        let clipboard = clipboard.and_then(|opened| {
            opened.inspect_err(|error| super::log(&format!("{name}'s clipboard: {error}"))).ok()
        });
        let machine = machine.map(|machine| machine.0);
        Ok(Self::Open { frames, input, memory: Arc::clone(memory), clipboard, machine })
    }

    /// Puts it into the viewer of process `pid`, where it stays open until that ends. So it's done once for a VMM.
    /// This side keeps a copy of the input alone: the viewer has the only ones of the others, so the VMM knows at once
    /// when it goes.
    pub(crate) fn put_into(self, name: &str, pid: u32) -> Result<(Handoff, Option<SerialPort>), String> {
        let (frames, input, memory, clipboard, machine) = match self {
            Self::Named(named) => return Ok((own_record(name, named), None)),
            Self::Open { frames, input, memory, clipboard, machine } => {
                (frames, input, memory, clipboard, machine)
            }
        };
        let put = |handle: BorrowedHandle, rights, what: &str| {
            give(handle, pid, rights).map_err(|error| format!("{name}'s {what}: {error}"))
        };
        let own_vmm = OwnVmm::Open {
            frames: put(frames.as_handle(), Rights::Same, "screen")?,
            input: input
                .as_ref()
                .map(|input| put(input.as_handle(), Rights::Same, "keyboard and pointer"))
                .transpose()?,
            memory: put(memory.as_handle(), Rights::Read, "pictures")?,
            // A window works without it too.
            clipboard: clipboard.and_then(|pipe| {
                put(pipe.as_handle(), Rights::Same, "clipboard").inspect_err(|error| super::log(error)).ok()
            }),
            machine,
            helper: None,
        };
        Ok((own_record(name, own_vmm), input))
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
