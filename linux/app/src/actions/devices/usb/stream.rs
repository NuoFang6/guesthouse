//! Only an explicit click starts the relay. The app owns its lifetime through a pipe.
use super::{Member, UsbFacts, UsbFunction, UsbState};
use crate::app::App;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::monitor::MAIN_SOCKET;
use guesthouse_app_core::process_stat::Seen;
use guesthouse_app_core::slots;
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::vm_args::XHCI_PORTS;
use guesthouse_plugins_core::usb::{Layout, Role};
use serde_json::json;
use std::fs::{self, File};
use std::io::Write;
use std::process::{Child, Command, Stdio};

/// Found on PATH, as a distro may keep it anywhere (NixOS has no /usr/bin).
const PYTHON: &str = "python3";

#[derive(Debug)]
pub struct Stream {
    machine: String,
    process: Seen,
    worker: Option<Child>,
    pub group: Vec<Member>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Closing the control pipe stops all sources before the virtual devices are removed.
        if let Some(mut worker) = self.worker.take() {
            worker.stdin.take();
            if let Ok(None) = worker.try_wait() {
                let _ = std::thread::Builder::new().name("USB relay cleanup".into()).spawn(move || {
                    let _ = worker.wait();
                });
            }
        }
    }
}

/// Only a single matching, enabled profile may suggest a layout. This is
/// declarative data, with no link from the relay back to a plugin.
fn layout(facts: &UsbFacts, model: &str) -> Option<Layout> {
    let mut layouts = facts
        .providers
        .values()
        .flat_map(|o| &o.profiles)
        .flat_map(|p| &p.slots)
        .filter(|slot| slot.role == Role::Gamepad && slot.model.as_deref() == Some(model))
        .filter_map(|slot| slot.layout.as_ref());
    let first = layouts.next()?;
    layouts.next().is_none().then(|| first.clone())
}

pub fn plan(facts: &UsbFacts, group: &[Member]) -> Option<String> {
    if !facts.running || !facts.checked || group.is_empty() {
        return None;
    }
    let models = facts.models?;
    let mut items = Vec::new();
    for member in group {
        let device = &member.device;
        let function = member.function?;
        if !device.functions.contains(&function) || !facts.available(device) {
            return None;
        }
        let kind = models.model(function)?;
        let model = format!("{}:{}", device.vendor, device.product);
        let profile = if function == UsbFunction::Gamepad { layout(facts, &model) } else { None };
        items.push(json!({"kind":kind,"model":model,"instance":device.instance?,
             "bus":device.bus,"address":device.address,"layout":profile}));
    }
    Some(json!({"machine":facts.machine,"pid":models.process.pid,"items":items}).to_string())
}

pub fn start(app: &mut App, machine: &Machine, choice: &str) {
    let Some(entry) =
        app.current().filter(|e| e.machine.id == machine.id && e.status.state == State::Running)
    else {
        return;
    };
    let (Some(qemu), Some(slot)) = (entry.status.qemu, entry.status.slot) else { return };
    let usb = &app.areas.devices.usb;
    let Some(facts) = usb.facts.as_ref().filter(|f| f.machine == machine.id) else { return };
    if facts.models.is_none_or(|models| models.process != qemu) || entry.status.busy {
        return;
    }
    if usb.stream.is_some() || plan(facts, &usb.group).as_deref() != Some(choice) {
        return;
    }
    let mut config: serde_json::Value = serde_json::from_str(choice).expect("validated USB plan");
    config["ports"] = json!(XHCI_PORTS);
    config["socket"] = json!(app.context.run_folder(Some(slots::number(slot))).join(MAIN_SOCKET));
    let program = app.context.paths.binary("usb-streams/relay.py");
    let log = app.context.paths.usb_stream_log(&machine.id);
    let output = log
        .parent()
        .map(fs::create_dir_all)
        .transpose()
        .ok()
        .and_then(|_| File::create(&log).ok())
        .and_then(|file| file.try_clone().ok().map(|copy| (file, copy)));
    let (out, err) = output.map_or((Stdio::null(), Stdio::null()), |(a, b)| (a.into(), b.into()));
    let Ok(mut worker) = Command::new(PYTHON)
        .args(["-I", "-B"])
        .arg(program)
        .stdin(Stdio::piped())
        .stdout(out)
        .stderr(err)
        .spawn()
    else {
        app.problem("Could not start USB streaming. Check the Linux Python installation.");
        return;
    };
    if writeln!(worker.stdin.as_mut().expect("piped input"), "{config}").is_err() {
        let _ = worker.wait();
        app.problem("Could not send the USB selection.");
        return;
    }
    let usb = &mut app.areas.devices.usb;
    usb.stream = Some(Stream {
        machine: machine.id.clone(),
        process: qemu,
        worker: Some(worker),
        group: std::mem::take(&mut usb.group),
    });
    usb.editing = None;
}

pub fn tick(app: &mut App) {
    let Some(active) = app.areas.devices.usb.stream.as_ref() else { return };
    let machine = active.machine.clone();
    let live = app.window.open
        && app.current().is_some_and(|entry| {
            entry.machine.id == active.machine
                && entry.status.state == State::Running
                && entry.status.qemu == Some(active.process)
        });
    let state = &mut app.areas.devices.usb;
    if !live {
        state.stream = None;
        return;
    }
    if let Some(session) = &mut state.stream
        && !matches!(session.worker.as_mut().expect("live relay").try_wait(), Ok(None))
    {
        state.stream = None;
        let log = app.context.paths.usb_stream_log(&machine);
        app.problem(format!(
            "USB streaming ended. Check the selected devices and the QEMU build, then choose the group again. The relay's log is {}.",
            log.display()
        ));
        super::read(app);
    }
}

impl UsbState {
    pub fn in_use(&self, id: &str) -> bool {
        self.stream.as_ref().is_some_and(|s| s.group.iter().any(|m| m.device.qemu_id() == id))
    }
}
