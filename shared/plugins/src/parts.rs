//! The manifest's lists that reach past the plugin's own folder: the ports between it and the guest,
//! and the USB devices it may give the machine. Both are shown to the user before the plugin is added,
//! and Guesthouse holds the plugin to them after.

use crate::failure::{Failure, Result};
use crate::shape::{NAME_LONGEST, is_word, plain_line, shown};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const PORT_NAME_LONGEST: usize = 20;
pub const PORTS_MOST: usize = 8;
pub const USB_MATCHES_MOST: usize = 32;
const USB_ID_DIGITS: usize = 4;
/// The ports Guesthouse's own programs listen on in a guest: the agent, the session's helpers and
/// remoteman's. A plugin's TCP port is a way to its own program, so it is never one of these.
pub const GUESTHOUSE_GUEST_PORTS: [u16; 6] = [7791, 8765, 8766, 8767, 8768, 8769];
/// What a serial port's name in the guest starts with, before the plugin's id and the port's name. A
/// Windows program opens it as `\\.\Global\NAME`, and a Linux one finds it in
/// `/dev/virtio-ports/NAME`.
pub const SERIAL_PORT_PREFIX: &str = "com.ruxn.guesthouse.plugin.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortKind {
    /// A virtio serial port of the plugin's own, which only SYSTEM and administrators can open in the
    /// guest. It needs no network and no firewall rule.
    Serial,
    /// A port the guest listens on, which Guesthouse forwards from a port it picks on this PC's
    /// loopback, as it does its own helpers'.
    Tcp,
}

impl PortKind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Serial => "serial",
            Self::Tcp => "tcp",
        }
    }
}

/// A port between the plugin and its program in the guest. It is made at the machine's start, so it
/// is there for every QEMU the start runs, and adding or removing one counts from the next start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestPort {
    pub name: String,
    pub kind: PortKind,
    /// The port the guest listens on, for a TCP port only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<u16>,
}

impl GuestPort {
    /// A serial port's name in the guest, which its program there opens it by. Ids and port names are
    /// lowercase letters, digits and hyphens, so no two plugins' ports share one.
    pub fn serial_name(&self, plugin: &str) -> String {
        format!("{SERIAL_PORT_PREFIX}{plugin}.{}", self.name)
    }

    /// What the user is told it is.
    pub fn described(&self) -> String {
        match (self.kind, self.guest) {
            (PortKind::Tcp, Some(port)) => format!("{} (TCP port {port} in the guest)", self.name),
            _ => format!("{} (a serial port)", self.name),
        }
    }
}

pub(crate) fn check_ports(ports: &[GuestPort]) -> Result<()> {
    if ports.len() > PORTS_MOST {
        return Err(Failure(format!("A plugin declares at most {PORTS_MOST} guest ports.")));
    }
    let mut names = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    for port in ports {
        if !is_word(&port.name, PORT_NAME_LONGEST, '-') {
            return Err(Failure(format!(
                "\"{}\" is not a name a guest port can have. A name is up to {PORT_NAME_LONGEST} \
                 lowercase letters, digits and hyphens, starting with a letter.",
                shown(&port.name)
            )));
        }
        if !names.insert(&port.name) {
            return Err(Failure(format!("The plugin declares the guest port {} twice.", port.name)));
        }
        match (port.kind, port.guest) {
            (PortKind::Tcp, None | Some(0)) => {
                return Err(Failure(format!(
                    "The guest port {} is a TCP port, so it says which port the guest listens on, \
                     from 1 to 65535, as guest.",
                    port.name
                )));
            }
            (PortKind::Serial, Some(_)) => {
                return Err(Failure(format!(
                    "The guest port {} is a serial port, which has no guest port number.",
                    port.name
                )));
            }
            (PortKind::Tcp, Some(number)) if GUESTHOUSE_GUEST_PORTS.contains(&number) => {
                return Err(Failure(format!(
                    "TCP port {number} in the guest is Guesthouse's own, so the guest port {} can't be it.",
                    port.name
                )));
            }
            (PortKind::Tcp, Some(number)) if !numbers.insert(number) => {
                return Err(Failure(format!("The plugin declares TCP port {number} in the guest twice.")));
            }
            _ => {}
        }
    }
    Ok(())
}

/// A USB device the plugin may give the machine, by its vendor id and its product id, or by its vendor
/// id alone with `*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsbMatch {
    /// `045e:028e`, or `045e:*` for every product of the vendor, in lowercase hex.
    #[serde(rename = "match")]
    pub pattern: String,
    /// What the devices are, for the user, when the ids alone wouldn't tell them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

fn usb_id(text: &str) -> Option<u16> {
    let shaped =
        text.len() == USB_ID_DIGITS && text.chars().all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'));
    shaped.then(|| u16::from_str_radix(text, 16).ok()).flatten()
}

impl UsbMatch {
    /// Whether a device with these ids is one the plugin may give the machine.
    pub fn matches(&self, vendor: u16, product: u16) -> bool {
        let Some((wanted_vendor, wanted_product)) = self.pattern.split_once(':') else { return false };
        usb_id(wanted_vendor) == Some(vendor)
            && (wanted_product == "*" || usb_id(wanted_product) == Some(product))
    }

    pub fn described(&self) -> String {
        match &self.label {
            Some(label) => format!("{} ({label})", self.pattern),
            None => self.pattern.clone(),
        }
    }
}

pub(crate) fn check_usb(matches: &[UsbMatch]) -> Result<()> {
    if matches.len() > USB_MATCHES_MOST {
        return Err(Failure(format!("A plugin lists at most {USB_MATCHES_MOST} USB matches.")));
    }
    let mut seen = BTreeSet::new();
    for usb in matches {
        let fine = usb.pattern.split_once(':').is_some_and(|(vendor, product)| {
            usb_id(vendor).is_some() && (product == "*" || usb_id(product).is_some())
        });
        if !fine {
            return Err(Failure(format!(
                "\"{}\" is not a USB match. A match is a vendor id and a product id in lowercase hex, \
                 such as 045e:028e, or a vendor id and *, such as 045e:*.",
                shown(&usb.pattern)
            )));
        }
        if !seen.insert(&usb.pattern) {
            return Err(Failure(format!("The plugin lists the USB match {} twice.", usb.pattern)));
        }
        if let Some(label) = &usb.label {
            plain_line("USB match's label", label, NAME_LONGEST)?;
        }
    }
    Ok(())
}
