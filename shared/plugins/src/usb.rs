//! Profiles name functions for the user to select. A profile does not grant device access.
use crate::shape::{ID_LONGEST, NAME_LONGEST, is_word, plain_line};
use crate::{Failure, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ops::RangeInclusive;

pub const MAX_PROFILES: usize = 8;
pub const MAX_MEMBERS: usize = 4;
const ID_DIGITS: usize = 4;
const GROUP_KEY_DIGITS: usize = 32;
/// The longest setup instructions, in characters.
const SETUP_INSTRUCTIONS_LONGEST: usize = 220;
/// The Linux button codes a face button may have: `BTN_MISC`'s buttons, the joystick and gamepad
/// buttons from `BTN_JOYSTICK`, and the extra ones from `BTN_TRIGGER_HAPPY`.
const FACE_BUTTONS: [RangeInclusive<u16>; 3] = [0x100..=0x10f, 0x120..=0x13f, 0x2c0..=0x2e7];
/// `ABS_CNT`, one past the last Linux axis code.
const AXIS_CODES: u8 = 0x40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Camera,
    Gamepad,
    Microphone,
    Playback,
    SerialPort,
    Info,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Gamepad => "Gamepad",
            Self::Microphone => "Microphone",
            Self::Playback => "Playback",
            Self::SerialPort => "Serial port",
            Self::Info => "Device info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    /// Linux button codes in south, east, west and north order.
    pub face: [u16; 4],
    /// Left X/Y, right X/Y, left trigger and right trigger.
    pub axes: [u8; 6],
}

impl Layout {
    fn valid(&self) -> bool {
        self.face.iter().all(|k| FACE_BUTTONS.iter().any(|codes| codes.contains(k)))
            && self.face.iter().collect::<BTreeSet<_>>().len() == self.face.len()
            && self.axes.iter().all(|a| *a < AXIS_CODES)
            && self.axes.iter().collect::<BTreeSet<_>>().len() == self.axes.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub role: Role,
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional static mapping. No event data goes back to the plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<Layout>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub slots: Vec<Slot>,
    /// Local hint only. It never selects, identifies or opens a device for the plugin.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub windows_driver: bool,
    /// Plain text for the local USB editor. Never a command, URL action or guest message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_instructions: Option<String>,
    /// Reference to a run_once program already declared in this plugin's Windows payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_installer: Option<String>,
}

impl Profile {
    /// Only single-device, exact info profiles can advise a physical handoff.
    pub fn driver_model(&self) -> Option<&str> {
        match self.slots.as_slice() {
            [Slot { role: Role::Info, model: Some(model), layout: None }] if self.windows_driver => {
                Some(model)
            }
            _ => None,
        }
    }

    pub fn description(&self) -> String {
        if let Some(model) = self.driver_model() {
            let mut label = format!("{} — Windows driver suggestion ({model})", self.name);
            if let Some(program) = &self.driver_installer {
                label.push_str(&format!(" · Installer: {program}"));
            }
            return label;
        }
        let roles = self
            .slots
            .iter()
            .map(|slot| match &slot.model {
                None => slot.role.label().to_string(),
                Some(model) if slot.layout.is_some() => format!("Gamepad layout ({model})"),
                Some(model) => format!("{} ({model})", slot.role.label()),
            })
            .collect::<Vec<_>>()
            .join(" + ");
        format!("{} — {roles}", self.name)
    }
}

pub fn check(profiles: &[Profile]) -> Result<()> {
    if profiles.len() > MAX_PROFILES {
        return Err(Failure(format!("List at most {MAX_PROFILES} USB profiles.")));
    }
    let mut ids = BTreeSet::new();
    for profile in profiles {
        if !is_word(&profile.id, ID_LONGEST, '-') || !ids.insert(&profile.id) {
            return Err(Failure::new("USB profiles need unique lowercase IDs."));
        }
        plain_line("USB profile name", &profile.name, NAME_LONGEST)?;
        if !(1..=MAX_MEMBERS).contains(&profile.slots.len()) {
            return Err(Failure(format!("List one to {MAX_MEMBERS} functions per USB profile.")));
        }
        if profile.windows_driver && profile.driver_model().is_none() {
            return Err(Failure::new("A Windows driver suggestion requires one exact device info match."));
        }
        if (profile.setup_instructions.is_some() || profile.driver_installer.is_some())
            && profile.driver_model().is_none()
        {
            return Err(Failure::new(
                "USB setup instructions and installer references need an exact Windows driver profile.",
            ));
        }
        if let Some(text) = &profile.setup_instructions {
            plain_line("USB setup instructions", text, SETUP_INSTRUCTIONS_LONGEST)?;
        }
        let mut roles = BTreeSet::new();
        for slot in &profile.slots {
            if !roles.insert(slot.role) {
                return Err(Failure::new("List a role once per USB profile."));
            }
            if let Some(layout) = &slot.layout
                && (slot.role != Role::Gamepad
                    || slot.model.is_none()
                    || profile.slots.len() != 1
                    || !layout.valid())
            {
                return Err(Failure::new(
                    "A controller layout requires a single exact gamepad match and distinct control codes.",
                ));
            }
            if let Some(model) = &slot.model {
                let valid = |part: &str| {
                    part.len() == ID_DIGITS
                        && part.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                };
                if !model.split_once(':').is_some_and(|(v, p)| valid(v) && valid(p)) {
                    return Err(Failure::new(
                        "A USB profile match must be an exact lowercase ID such as 1234:abcd.",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Typed metadata, never a device path, serial, capture stream or handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub role: Role,
    pub vendor: u16,
    pub product: u16,
    pub interface_classes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub profile: String,
    /// Stable across connections for this VM, provider and profile. Not a hardware identity.
    pub key: String,
    pub members: Vec<Member>,
}

impl Group {
    pub(crate) fn check(&self) -> std::result::Result<(), &'static str> {
        if !is_word(&self.profile, ID_LONGEST, '-')
            || self.key.len() != GROUP_KEY_DIGITS
            || !self.key.bytes().all(|c| c.is_ascii_hexdigit())
            || self.members.len() > MAX_MEMBERS
        {
            return Err("invalid USB group");
        }
        let mut roles = BTreeSet::new();
        for member in &self.members {
            if !roles.insert(member.role) || !member.interface_classes.windows(2).all(|w| w[0] < w[1]) {
                return Err("duplicate USB role or invalid interface classes");
            }
        }
        Ok(())
    }

    pub fn packet(&self) -> Vec<u8> {
        let mut value = serde_json::to_value(self).expect("a USB group is plain data");
        value["t"] = "usb-group".into();
        serde_json::to_vec(&value).expect("USB group packet")
    }
}
