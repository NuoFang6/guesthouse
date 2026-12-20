//! A plugin supplies a model label and optional setup guidance. Only the host can turn a new, explicit decision into Attach.
use super::{App, Asked, DevicesMsg, Machine, Message, State, UsbDevice, UsbFacts, UsbState};
use guesthouse_app_core::machine::Kind;
use guesthouse_app_core::plugins::provider;
use guesthouse_app_core::process_stat::Seen;
use guesthouse_app_core::tasks::{Status, status};
use guesthouse_app_core::usb::{attach_usb, checked_attached_usb, usb_devices};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub device: UsbDevice,
    pub provider: String,
    pub model: String,
    pub setup_instructions: Option<String>,
    pub driver_installer: Option<String>,
    session: Seen,
    generation: String,
    profile: String,
    machine: String,
}

impl Suggestion {
    pub fn key(&self) -> String {
        serde_json::json!([
            self.machine,
            self.session.pid,
            self.device.qemu_id(),
            self.device.instance,
            self.provider,
            self.profile,
            self.generation,
            self.model,
            self.setup_instructions,
            self.driver_installer
        ])
        .to_string()
    }
}

fn suggested(machine: &Machine, run: &Status, facts: &UsbFacts, device: &UsbDevice) -> Option<Suggestion> {
    if machine.kind != Kind::Windows
        || facts.machine != machine.id
        || !facts.running
        || !facts.can_attach()
        || run.state != State::Running
        || run.busy
        || !device.functions.is_empty()
        || !facts.available(device)
        || facts.shared(&device.qemu_id())
    {
        return None;
    }
    let model = format!("{}:{}", device.vendor, device.product);
    let mut matches = facts
        .providers
        .iter()
        .flat_map(|(id, offer)| offer.profiles.iter().map(move |profile| (id, offer, profile)))
        .filter(|(_, _, p)| p.driver_model() == Some(model.as_str()));
    let (id, offer, profile) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(Suggestion {
        device: device.clone(),
        provider: id.clone(),
        model: profile.name.clone(),
        setup_instructions: profile.setup_instructions.clone(),
        driver_installer: profile.driver_installer.clone(),
        session: run.qemu?,
        generation: offer.generation.clone(),
        profile: profile.id.clone(),
        machine: machine.id.clone(),
    })
}

pub fn for_editor(machine: &Machine, run: &Status, state: &UsbState) -> Option<Suggestion> {
    let edit = state.editing.as_ref()?;
    if state.saving || state.in_use(&edit.device.qemu_id()) || edit.machine != machine.id {
        return None;
    }
    let facts = state.facts.as_ref()?;
    let saved = facts.labels.get(&edit.device.qemu_id()).map_or("", |a| a.text.as_str());
    if edit.text != saved {
        return None;
    }
    suggested(machine, run, facts, &edit.device)
}

fn current(app: &App) -> Option<Suggestion> {
    let entry = app.current()?;
    for_editor(&entry.machine, &entry.status, &app.areas.devices.usb)
}

pub fn ask(app: &mut App, key: &str) {
    if let Some(hint) = current(app).filter(|h| h.key() == key) {
        app.areas.devices.question = Some((hint.machine.clone(), Asked::WindowsDriver(Box::new(hint))));
        app.page_to_end += 1;
    }
}

pub fn confirm(app: &mut App, machine: &Machine, hint: Suggestion) {
    if machine.id != hint.machine || current(app).as_ref() != Some(&hint) {
        return;
    }
    if !hint.device.can_open(&app.context) {
        // The normal permissions instructions never open a device for us.
        super::attach(app, machine, &hint.device.qemu_id());
        return;
    }
    let machine = machine.clone();
    app.areas.devices.usb.editing = None;
    app.jobs.spawn(format!("attach usb {}", machine.id), move |context| {
        let run = status(context, &machine);
        let attached = checked_attached_usb(context, &machine);
        let facts = UsbFacts {
            machine: machine.id.clone(),
            running: run.state == State::Running,
            checked: attached.is_some(),
            attached: attached.unwrap_or_default(),
            providers: provider::offers(context, &machine),
            devices: usb_devices(context),
            ..Default::default()
        };
        let result = if suggested(&machine, &run, &facts, &hint.device).as_ref() == Some(&hint) {
            attach_usb(context, &machine, &hint.device).map_err(|e| e.0)
        } else {
            Err("The USB device, plugin or VM changed. Look again and confirm the device.".into())
        };
        Message::Devices(DevicesMsg::UsbChanged(result))
    });
}
