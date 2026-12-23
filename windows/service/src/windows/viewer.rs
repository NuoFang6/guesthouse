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
//! A machine on Guesthouse's own VMM has no such sockets. Its viewer is told the VMM's pipes and opens them.
//! The VMM shows the picture to the last viewer that came, so nothing takes it from a window that is open.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use guesthouse_frames_core::wire::{GUEST_PORT, SESSION_PORT};
use guesthouse_hcs::hvsock::handoff::{Handoff, OwnVmm};
use guesthouse_hcs::hvsock::{HvStream, parse_guid};
use guesthouse_hcs::system::ComputeSystem;
use guesthouse_host_windows::windows::native_vmm::Reach;

use super::session::{self, Viewer};

/// The viewer's program, beside the service's.
const VIEWER: &str = "guesthouse-viewer.exe";
/// How long the guest's screen may take to answer. A guest without one doesn't answer at all.
const SCREEN_PATIENCE: Duration = Duration::from_secs(3);
/// How long a Windows guest's helper may take; a Linux guest has none.
const HELPER_PATIENCE: Duration = Duration::from_millis(500);
/// How long after the viewer opens the service keeps trying a socket that didn't answer: a slow
/// first boot with a desktop, or someone signing in a while after.
const KEEP_TRYING: Duration = Duration::from_secs(60 * 60);
/// The pause between tries, which is also how soon the service notices the viewer has closed.
const BETWEEN_TRIES: Duration = Duration::from_secs(1);
/// How long the service keeps its own copies of the sockets: the viewer makes its copies as it
/// is given them, and a socket handed over closes if every copy has gone before then.
const KEPT: Duration = Duration::from_secs(30);

static LIVE_VIEWERS: Mutex<Option<HashMap<String, Vec<u32>>>> = Mutex::new(None);
static LAST_SNAPSHOT: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

fn process_alive(pid: u32) -> bool {
    // SAFETY: queries exit status of a viewer process we previously launched.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        CloseHandle(handle);
        alive
    }
}

pub(super) fn record_live_viewer(name: &str, pid: u32) {
    let mut guard = LIVE_VIEWERS.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    let list = map.entry(name.to_owned()).or_default();
    list.retain(|&p| process_alive(p));
    if !list.contains(&pid) {
        list.push(pid);
    }
}

pub(super) fn has_live_viewer(name: &str) -> bool {
    let mut guard = LIVE_VIEWERS.lock().unwrap();
    let Some(map) = guard.as_mut() else {
        return false;
    };
    let Some(list) = map.get_mut(name) else {
        return false;
    };
    list.retain(|&p| process_alive(p));
    !list.is_empty()
}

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
    let pid = open_with_args(machine, &args)?;
    record_live_viewer(machine.name, pid);
    Ok(())
}

/// Saves a one-shot preview JPEG of `machine` when no live viewer window is open for it.
pub fn capture_preview(machine: Machine, card: Option<&str>) -> Result<(), String> {
    let name = machine.name;
    if has_live_viewer(name) {
        return Ok(());
    }
    {
        let mut guard = LAST_SNAPSHOT.lock().unwrap();
        let map = guard.get_or_insert_with(HashMap::new);
        if map.get(name).is_some_and(|t| t.elapsed() < Duration::from_secs(6)) {
            return Ok(());
        }
        map.insert(name.to_owned(), Instant::now());
    }
    let mut args = vec!["--snapshot"];
    push_card_arg(&mut args, card);
    open_with_args(machine, &args)?;
    Ok(())
}

pub(super) fn push_card_arg<'a>(args: &mut Vec<&'a str>, card: Option<&'a str>) {
    if let Some(card) = card.map(str::trim).filter(|c| !c.is_empty() && !c.contains('"')) {
        args.push("--card");
        args.push(card);
    }
}

pub(super) fn open_with_args(machine: Machine, args: &[&str]) -> Result<u32, String> {
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(VIEWER)))
        .filter(|program| program.is_file())
        .ok_or_else(|| format!("Guesthouse's viewer ({VIEWER}) isn't beside the service."))?;
    let Machine { id, name, linux, own_vmm } = machine;
    if let Some(reach) = own_vmm {
        // Nothing more will come, so its input closes as this returns.
        let record = own_handoff(name, reach).record();
        return session::start_viewer(&program, args, move |_| Ok(record)).map(|viewer| viewer.pid);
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
    let viewer = session::start_viewer(&program, args, move |pid| {
        Ok(handoff(vm, &name_owned, pid, first.0.as_ref(), first.1.as_ref())?.record())
    })?;
    let pid = viewer.pid;
    let name = name.to_owned();
    let wants_helper = !linux;
    std::thread::spawn(move || keep_trying(&viewer, vm, &name, screen, helper, wants_helper));
    Ok(pid)
}

/// The record for the viewer of the machine `name` that Guesthouse's own VMM runs.
pub fn own_handoff(name: &str, reach: &Reach) -> Handoff {
    let (frames, input) = (reach.pipes.frames.clone(), reach.pipes.input.clone());
    let own_vmm = Some(OwnVmm { process: reach.process, frames, input });
    Handoff { vm: 0, name: name.to_owned(), screen: None, helper: None, own_vmm }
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
