//! USB devices, which can go to a running VM: the GTK app's `settings/usb.rs`, without GTK. What is
//! plugged in, and what the running VM has, are read on a job's thread when the USB card's tab shows,
//! when the machine starts or stops, on Look Again, and after an attach or detach.

use super::{Asked, DevicesMsg};
use crate::app::{App, Message};
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::usb::alias::{Alias, aliases, save_alias};
use guesthouse_app_core::usb::{UsbDevice, attach_usb, attached_usb, detach_usb, usb_devices};
use guesthouse_ui::areas::placement::{CardId, tab_of};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct Editing {
    pub machine: String,
    pub device: UsbDevice,
    pub text: String,
    pub persistent: bool,
}

pub struct SavedAlias {
    edit: Editing,
    result: Result<Alias, String>,
}

/// What was read, for one machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsbFacts {
    pub machine: String,
    /// Whether it ran when they were read: a machine that is off has nothing attached.
    pub running: bool,
    pub devices: Vec<UsbDevice>,
    pub labels: BTreeMap<String, Alias>,
    /// The QEMU ids of what is attached.
    pub attached: BTreeSet<String>,
}

/// What the area keeps of USB between messages.
#[derive(Debug, Default)]
pub struct UsbState {
    pub facts: Option<UsbFacts>,
    pub editing: Option<Editing>,
    pub saving: bool,
    reading: bool,
    /// The machine, and whether it ran and was busy, at the last read: a change reads again.
    asked_for: Option<(String, bool, bool)>,
}

/// Each second, on the USB card's tab: read again when the machine is another, or it started or stopped.
pub fn tick(app: &mut App) {
    if tab_of(CardId::Usb) != Some(app.tab) || !app.window.open {
        app.areas.devices.usb.asked_for = None;
        return;
    }
    let Some(entry) = app.current() else { return };
    let shown = (entry.machine.id.clone(), entry.status.state == State::Running, entry.status.busy);
    if app.areas.devices.usb.asked_for.as_ref() != Some(&shown) {
        read(app);
    }
}

/// Reads them for the machine shown.
pub fn read(app: &mut App) {
    let Some(entry) = app.current() else { return };
    let (machine, status) = (entry.machine.clone(), entry.status.clone());
    let running = status.state == State::Running;
    let usb = &mut app.areas.devices.usb;
    usb.asked_for = Some((machine.id.clone(), running, status.busy));
    if usb.reading {
        return;
    }
    usb.reading = true;
    app.jobs.spawn(format!("usb devices {}", machine.id), move |context| {
        let attached = if running { attached_usb(context, &machine) } else { BTreeSet::new() };
        let devices = usb_devices(context);
        let labels = aliases(context, &machine, &devices);
        Message::Devices(DevicesMsg::Usb(Box::new(UsbFacts {
            machine: machine.id.clone(),
            running,
            devices,
            labels,
            attached,
        })))
    });
}

pub fn took(app: &mut App, mut facts: UsbFacts) {
    let usb = &mut app.areas.devices.usb;
    usb.reading = false;
    let again = usb
        .asked_for
        .as_ref()
        .is_some_and(|(id, running, _)| *id != facts.machine || *running != facts.running);
    // Keep a temporary name only while the same enumeration is visible for this VM.
    if let Some(old) = usb.facts.as_ref().filter(|old| old.machine == facts.machine) {
        for device in &facts.devices {
            let key = device.qemu_id();
            if old.devices.contains(device)
                && let Some(label) = old.labels.get(&key).filter(|a| !a.persistent)
            {
                facts.labels.entry(key).or_insert_with(|| label.clone());
            }
        }
    }
    usb.editing.take_if(|e| {
        e.machine != facts.machine
            || !facts.devices.contains(&e.device)
            || facts.attached.contains(&e.device.qemu_id())
            || e.persistent != facts.labels.get(&e.device.qemu_id()).is_some_and(|a| a.persistent)
    });
    usb.facts = Some(facts);
    // The machine started or stopped while they were read, or it is another.
    if again {
        read(app);
    }
}

fn device(app: &App, machine: &Machine, id: &str) -> Option<UsbDevice> {
    let facts = app.areas.devices.usb.facts.as_ref().filter(|facts| facts.machine == machine.id)?;
    facts.devices.iter().find(|device| device.qemu_id() == id).cloned()
}

/// Attach: a device this user can't open first needs a step as root, and one this PC is using asks.
pub fn attach(app: &mut App, machine: &Machine, id: &str) {
    let Some(device) = device(app, machine, id) else { return };
    if !device.can_open(&app.context) {
        let body = format!(
            "This user cannot open {}. Run this once in a terminal, then attach it again. It gives every \
             device of this kind to your user alone, until the rule is taken out, which uninstall.sh offers.",
            device.name
        );
        let commands = device.access_command();
        app.areas.devices.question = Some((machine.id.clone(), Asked::RootStep { body, commands }));
    } else if device.roles.is_empty() {
        return change(app, machine, device, true);
    } else {
        app.areas.devices.question = Some((machine.id.clone(), Asked::AttachInUse(device)));
    }
    // The question is the USB card's last row, and the card is the Hardware page's last: scrolled to,
    // or it lands below the window and Attach looks like it did nothing (issue 872).
    app.page_to_end += 1;
}

pub fn detach(app: &mut App, machine: &Machine, id: &str) {
    if let Some(device) = device(app, machine, id) {
        change(app, machine, device, false);
    }
}

/// Attaches or detaches on a job, then reads again.
pub fn change(app: &mut App, machine: &Machine, device: UsbDevice, attach: bool) {
    let machine = machine.clone();
    let what = if attach { "attach usb" } else { "detach usb" };
    app.jobs.spawn(format!("{what} {}", machine.id), move |context| {
        let done = if attach {
            attach_usb(context, &machine, &device)
        } else {
            detach_usb(context, &machine, &device)
        };
        Message::Devices(DevicesMsg::UsbChanged(done.map_err(|failure| failure.0)))
    });
}

/// Inspecting a device and editing a label are local operations, even with the VM off.
pub fn edit(app: &mut App, machine: &Machine, id: &str) {
    let Some(device) = device(app, machine, id) else { return };
    let state = &mut app.areas.devices.usb;
    let Some(facts) = state.facts.as_ref() else { return };
    if state.saving || device.instance.is_none() || facts.attached.contains(id) {
        return;
    }
    if state.editing.take().is_some_and(|e| e.machine == machine.id && e.device == device) {
        return;
    }
    let current = facts.labels.get(id).cloned().unwrap_or_default();
    state.editing = Some(Editing {
        machine: machine.id.clone(),
        device,
        text: current.text,
        persistent: current.persistent,
    });
}

pub fn typed(app: &mut App, instance: u64, value: String) {
    let Some(machine) = app.current().map(|entry| entry.machine.id.clone()) else { return };
    let state = &mut app.areas.devices.usb;
    if !state.saving
        && let Some(editor) = state.editing.as_mut()
        && editor.machine == machine
        && editor.device.instance == Some(instance)
    {
        editor.text = value;
    }
}

pub fn save(app: &mut App, machine: &Machine, instance: u64) {
    let state = &mut app.areas.devices.usb;
    let Some(edit) = state.editing.clone() else { return };
    if state.saving || edit.machine != machine.id || edit.device.instance != Some(instance) {
        return;
    }
    state.saving = true;
    let machine = machine.clone();
    app.jobs.spawn("save USB alias".to_string(), move |context| {
        let result =
            save_alias(context, &machine, &edit.device, &edit.text, edit.persistent).map_err(|e| e.0);
        Message::Devices(DevicesMsg::UsbAlias(Box::new(SavedAlias { edit, result })))
    });
}

pub fn saved(app: &mut App, done: SavedAlias) {
    let state = &mut app.areas.devices.usb;
    state.saving = false;
    let SavedAlias { edit, result } = done;
    match result {
        Ok(label) => {
            if let Some(facts) = state.facts.as_mut()
                && facts.machine == edit.machine
                && facts.devices.contains(&edit.device)
            {
                facts.labels.insert(edit.device.qemu_id(), label);
            }
            state.editing.take_if(|e| e.machine == edit.machine && e.device == edit.device);
        }
        Err(message) => app.problem(message),
    }
    read(app);
}
