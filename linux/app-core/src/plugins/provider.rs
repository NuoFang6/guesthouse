//! A decision made in the app, delivered to the plugin host for this slot.
//! No device paths, names or aliases are part of the plugin packet.
use super::{Connection, FOLDER, pid, read_state};
use crate::context::Context;
use crate::machine::Machine;
use crate::tasks::slot_of;
use crate::usb::{UsbDevice, UsbFunction};
use crate::{Failure, Result};
use guesthouse_plugins_core::usb::{Profile, Role};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) const CONTROL: &str = "usb.control";

/// Local UI state. Each change or reconnect makes earlier buttons stale.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub generation: String,
    pub profiles: Vec<Profile>,
    pub active: Option<String>,
    pub busy: Vec<String>,
    /// Why the last group ended by itself, until another starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub id: String,
    pub instance: u64,
    pub model: String,
    pub role: Role,
}

impl Pick {
    pub fn from_device(device: &UsbDevice, function: Option<UsbFunction>) -> Option<Self> {
        let role = match function {
            None => Role::Info,
            Some(UsbFunction::Camera) => Role::Camera,
            Some(UsbFunction::Gamepad) => Role::Gamepad,
            Some(UsbFunction::Microphone) => Role::Microphone,
            Some(UsbFunction::Playback) => Role::Playback,
            Some(UsbFunction::SerialPort) => Role::SerialPort,
            // Never guess that a generic input is a camera or microphone.
            Some(UsbFunction::VideoInput | UsbFunction::AudioInput) => return None,
        };
        if function.is_some_and(|f| !device.functions.contains(&f)) {
            return None;
        }
        Some(Self {
            id: device.qemu_id(),
            instance: device.instance?,
            model: format!("{}:{}", device.vendor, device.product),
            role,
        })
    }
    pub(super) fn matches(&self, device: &UsbDevice) -> bool {
        device
            .functions
            .iter()
            .copied()
            .map(Some)
            .chain([None])
            .any(|function| Self::from_device(device, function).as_ref() == Some(self))
    }
}

/// All slots must match exactly once. A subset may never include another role by accident.
pub fn fits(profile: &Profile, picks: &[Pick]) -> bool {
    // Static suggestions cannot be converted into an information-sharing grant.
    !profile.windows_driver
        && profile.slots.len() == picks.len()
        && profile.slots.iter().all(|slot| {
            picks.iter().any(|pick| {
                pick.role == slot.role && slot.model.as_ref().is_none_or(|model| model == &pick.model)
            })
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub machine: String,
    pub plugin: String,
    pub generation: String,
    /// None stops the offer's current group.
    pub profile: Option<String>,
    pub picks: Vec<Pick>,
}

pub fn offers(context: &Context, machine: &Machine) -> BTreeMap<String, Offer> {
    let Some(slot) = slot_of(context, machine) else { return BTreeMap::new() };
    if pid(context, Some(slot)).is_none() {
        return BTreeMap::new();
    }
    read_state(&context.notes_folder(Some(slot))).usb
}

/// Executed on the job thread. Wait for the host to confirm a live selection.
pub fn decide(context: &Context, machine: &Machine, decision: &Decision) -> Result<()> {
    let stale =
        || Failure::new("USB sharing could not be confirmed. Check the device and plugin, then look again.");
    if machine.id != decision.machine {
        return Err(stale());
    }
    let slot = slot_of(context, machine).ok_or_else(stale)?;
    let path = context.notes_folder(Some(slot)).join(FOLDER).join(CONTROL);
    let link = Connection::connect_without_waiting(&path).map_err(|_| stale())?;
    let bytes = serde_json::to_vec(decision).map_err(|_| stale())?;
    link.send(&bytes, &[]).map_err(|_| stale())?;
    let timeout = Timespec { tv_sec: 3, tv_nsec: 0 };
    let mut fds = [PollFd::new(&link, PollFlags::IN)];
    poll(&mut fds, Some(&timeout)).map_err(|_| stale())?;
    match link.receive() {
        Ok(super::link::Received::Packet(bytes)) if bytes == b"ok" => Ok(()),
        _ => Err(stale()),
    }
}
