//! USB devices, which can go to a running VM: the GTK app's `settings/usb.rs`, without GTK. What is
//! plugged in, and what the running VM has, are read on a job's thread when the USB card's tab shows,
//! when the machine starts or stops, on Look Again, and after an attach or detach.

pub mod driver;
pub mod stream;
use super::{Asked, DevicesMsg};
use crate::app::{App, Message};
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::plugins::provider::{self, Decision, Offer, Pick};
use guesthouse_app_core::tasks::State;
use guesthouse_app_core::usb::alias::{Alias, aliases, save_alias};
use guesthouse_app_core::usb::models::{self, Capabilities};
use guesthouse_app_core::usb::{
    Ended, Found, ReadOnlySelection, UsbDevice, UsbFunction, attach_usb, checked_attached_usb, detach_usb,
    usb_devices,
};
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
    /// Models actually offered by this VM. A missing answer leaves local editing available.
    pub models: Option<Capabilities>,
    pub devices: Vec<UsbDevice>,
    pub labels: BTreeMap<String, Alias>,
    /// The QEMU ids of what is attached.
    pub attached: BTreeSet<String>,
    pub checked: bool,
    pub providers: BTreeMap<String, Offer>,
}

/// What the area keeps of USB between messages.
#[derive(Debug, Default)]
pub struct UsbState {
    pub facts: Option<UsbFacts>,
    pub editing: Option<Editing>,
    pub saving: bool,
    /// Local to the displayed machine. A selection confers no access.
    pub group: Vec<Member>,
    pub stream: Option<stream::Stream>,
    pub new_device: Option<u64>,
    reading: bool,
    /// The machine, and whether it ran and was busy, at the last read: a change reads again.
    asked_for: Option<(String, bool, bool)>,
}

/// Each second, on the USB card's tab: read again when the machine is another, or it started or stopped.
pub fn tick(app: &mut App) {
    stream::tick(app);
    if tab_of(CardId::Usb) != Some(app.tab) || !app.window.open {
        app.areas.devices.usb.asked_for = None;
        return;
    }
    let Some(entry) = app.current() else { return };
    let shown = (entry.machine.id.clone(), entry.status.state == State::Running, entry.status.busy);
    let state = &app.areas.devices.usb;
    if state.asked_for.as_ref() != Some(&shown)
        || state.editing.is_some()
        || !state.group.is_empty()
        || state.facts.as_ref().is_some_and(|f| f.providers.values().any(|p| p.active.is_some()))
    {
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
        let attached = if running { checked_attached_usb(context, &machine) } else { Some(BTreeSet::new()) };
        let devices = usb_devices(context);
        let labels = aliases(context, &machine, &devices);
        Message::Devices(DevicesMsg::Usb(Box::new(UsbFacts {
            machine: machine.id.clone(),
            running,
            models: if running { models::capabilities(context, &machine) } else { None },
            devices,
            labels,
            providers: if running { provider::offers(context, &machine) } else { BTreeMap::new() },
            checked: attached.is_some(),
            attached: attached.unwrap_or_default(),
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
    let old = usb.facts.as_ref().filter(|old| old.machine == facts.machine && old.running == facts.running);
    usb.new_device = old.and_then(|old| {
        let mut added = facts
            .devices
            .iter()
            .filter(|device| !old.devices.iter().any(|other| other.instance == device.instance));
        let one = added.next()?.instance?;
        added.next().is_none().then_some(one)
    });
    // A replacement at the same address, a missing member or one the VM has now ends the whole group,
    // and says why. A monitor that didn't answer keeps it for the next read. Never pick a fallback.
    let mut told = None;
    if old.is_none() {
        usb.group.clear();
    } else if let Some(why) = usb.group.iter().find_map(|member| facts.ended(&member.device)) {
        usb.group.clear();
        told = Some(format!("The local USB group was cleared. {}", why.reason()));
    }
    // A share the plugin host ended by itself says why.
    for (plugin, offer) in &facts.providers {
        let was = old.and_then(|old| old.providers.get(plugin)).is_some_and(|o| o.active.is_some());
        if let Some(why) = offer.ended.as_ref().filter(|_| was && offer.active.is_none()) {
            told = Some(format!("Stopped sharing USB details with {plugin}. {why}"));
        }
    }
    // Keep a temporary name only while the same enumeration is visible for this VM.
    if let Some(old) = usb.facts.as_ref().filter(|old| old.machine == facts.machine) {
        for device in &facts.devices {
            let key = device.qemu_id();
            if old.devices.iter().any(|seen| seen.same_connection(device))
                && let Some(label) = old.labels.get(&key).filter(|a| !a.persistent)
            {
                facts.labels.entry(key).or_insert_with(|| label.clone());
            }
        }
    }
    let fresh = |e: &Editing| facts.devices.iter().find(|device| device.same_connection(&e.device)).cloned();
    usb.editing.take_if(|e| {
        e.machine != facts.machine
            || fresh(e).is_none()
            || facts.attached.contains(&e.device.qemu_id())
            || e.persistent != facts.labels.get(&e.device.qemu_id()).is_some_and(|a| a.persistent)
    });
    // The editor shows the device as it is now, as a driver may have bound since.
    if let Some(edit) = usb.editing.as_mut()
        && let Some(device) = fresh(edit)
    {
        edit.device = device;
    }
    usb.facts = Some(facts);
    if let Some(text) = told {
        app.problem(text);
    }
    // The machine started or stopped while they were read, or it is another.
    if again {
        read(app);
    }
}

fn device(app: &App, machine: &Machine, id: &str) -> Option<UsbDevice> {
    let facts = app.areas.devices.usb.facts.as_ref().filter(|facts| facts.machine == machine.id)?;
    facts.devices.iter().find(|device| device.qemu_id() == id).cloned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub device: UsbDevice,
    pub function: Option<UsbFunction>,
}

impl Member {
    pub fn label(&self) -> &'static str {
        self.function.map_or("Device info", UsbFunction::label)
    }
}

impl UsbFacts {
    pub fn can_attach(&self) -> bool {
        self.models.is_none_or(|caps| caps.attach)
    }

    pub fn shared(&self, id: &str) -> bool {
        self.providers.values().any(|offer| offer.busy.iter().any(|item| item == id))
    }

    /// Only a complete local group may be submitted, never the closest subset.
    pub fn choices(&self, members: &[Member]) -> Vec<(String, String, bool)> {
        let mut rows = Vec::new();
        let picked: Option<Vec<_>> =
            members.iter().map(|m| Pick::from_device(&m.device, m.function)).collect();
        for (plugin, offer) in &self.providers {
            for profile in &offer.profiles {
                let stop = offer.active.as_ref() == Some(&profile.id);
                let picks = if stop {
                    Vec::new()
                } else if offer.active.is_none()
                    && let Some(group) = picked.as_ref().filter(|g| provider::fits(profile, g))
                    && members.iter().all(|m| self.available(&m.device))
                {
                    group.clone()
                } else {
                    continue;
                };
                let decision = Decision {
                    machine: self.machine.clone(),
                    plugin: plugin.clone(),
                    generation: offer.generation.clone(),
                    profile: (!stop).then(|| profile.id.clone()),
                    picks,
                };
                let text = serde_json::to_string(&decision).expect("a local USB choice");
                rows.push((format!("{plugin} · {}", profile.name), text, stop));
            }
        }
        rows
    }

    pub fn available(&self, device: &UsbDevice) -> bool {
        matches!(self.look(device), Found::Here(_))
    }

    /// Why a device can't stay in a group, when this read knows. A monitor that didn't answer leaves
    /// only whether it is still plugged in known.
    pub fn ended(&self, device: &UsbDevice) -> Option<Ended> {
        match self.look(device) {
            Found::Ended(why) => Some(why),
            Found::Here(_) | Found::Unknown => None,
        }
    }

    fn look(&self, device: &UsbDevice) -> Found {
        ReadOnlySelection::select(device).look(&self.devices, self.checked.then_some(&self.attached))
    }

    pub fn summary(&self, members: &[Member]) -> String {
        members
            .iter()
            .map(|member| {
                let device = &member.device;
                let alias =
                    self.labels.get(&device.qemu_id()).map(|a| a.text.as_str()).filter(|a| !a.is_empty());
                format!("{} · {}", member.label(), alias.unwrap_or(&device.name))
            })
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

pub const MAX_GROUP: usize = 4;

pub fn share(app: &mut App, machine: &Machine, choice: &str) {
    let state = &app.areas.devices.usb;
    let Some(facts) = state.facts.as_ref().filter(|f| f.running && f.machine == machine.id) else { return };
    if !facts.choices(&state.group).iter().any(|(_, item, _)| item == choice) {
        return;
    }
    let Ok(decision) = serde_json::from_str::<Decision>(choice) else { return };
    let machine = machine.clone();
    app.jobs.spawn("share USB information", move |context| {
        Message::Devices(DevicesMsg::UsbChanged(
            provider::decide(context, &machine, &decision).map_err(|e| e.0),
        ))
    });
}

/// Recheck the open row and the observed enumeration before changing a role.
pub fn choose(app: &mut App, machine: &Machine, id: &str, instance: u64, role: &str) {
    let state = &mut app.areas.devices.usb;
    let Some(facts) = state.facts.as_ref().filter(|f| f.machine == machine.id) else { return };
    let Some(edit) = state.editing.as_ref().filter(|edit| edit.machine == machine.id) else { return };
    let device = &edit.device;
    if device.qemu_id() != id || device.instance != Some(instance) || !facts.available(device) {
        return;
    }
    let function = device.functions.iter().copied().find(|f| f.label() == role);
    let choice = Member { device: device.clone(), function };
    if choice.label() != role {
        return;
    }
    if let Some(index) = state.group.iter().position(|m| m.function == function) {
        if state.group[index] == choice {
            state.group.remove(index);
        }
    } else if state.group.len() < MAX_GROUP {
        state.group.push(choice);
    }
}

/// Attach: a device this user can't open first needs a step as root, and one this PC is using asks.
pub fn attach(app: &mut App, machine: &Machine, id: &str) {
    let Some(device) = device(app, machine, id) else { return };
    if app.areas.devices.usb.in_use(id)
        || app.areas.devices.usb.facts.as_ref().is_some_and(|facts| !facts.can_attach() || facts.shared(id))
    {
        return;
    }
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
    if attach && app.areas.devices.usb.in_use(&device.qemu_id()) {
        return;
    }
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
                && facts.devices.iter().any(|device| device.same_connection(&edit.device))
            {
                facts.labels.insert(edit.device.qemu_id(), label);
            }
            state.editing.take_if(|e| e.machine == edit.machine && e.device.same_connection(&edit.device));
        }
        Err(message) => app.problem(message),
    }
    read(app);
}
