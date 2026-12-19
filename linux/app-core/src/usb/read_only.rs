//! A fallback for any enumerated USB device, including vendor-specific ones.
//! Only the projection below crosses the boundary. The guest gets no host
//! path, file handle, raw descriptor, input report or request channel.
use super::UsbDevice;
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadOnlyInfo {
    pub vendor: u16,
    pub product: u16,
    pub interface_classes: Vec<u8>,
}

/// Why a selection ended. It stays ended, and the user is told this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Nothing is selected, or it was stopped.
    Stopped,
    /// It was unplugged, or another device is at its bus and address now.
    Gone,
    /// The VM has the whole device now.
    Attached,
    /// The device can't be told apart from another, or its IDs can't be read.
    Unreadable,
}

impl Ended {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Stopped => "Sharing was stopped.",
            Self::Gone => "The USB device was unplugged or replaced.",
            Self::Attached => "The USB device was attached to the VM.",
            Self::Unreadable => "The USB device's IDs could not be read.",
        }
    }
}

/// What a fresh look found for a selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// It is plugged in as it was selected, and the VM doesn't have it.
    Here(ReadOnlyInfo),
    /// It is plugged in as it was selected, and QEMU's monitor didn't say whether the VM has it. The
    /// selection stays, for a later look to know.
    Unknown,
    Ended(Ended),
}

/// One explicit selection for a single VM session. Drop it on VM shutdown.
/// A disconnect or changed binding permanently invalidates this selection.
#[derive(Debug, Default)]
pub struct ReadOnlySelection(Option<UsbDevice>);

impl ReadOnlySelection {
    pub fn select(device: &UsbDevice) -> Self {
        Self(Some(device.clone()))
    }

    pub fn stop(&mut self) {
        self.0 = None;
    }

    /// Looks at a fresh inventory and the physical attachments for this VM, `None` when the monitor
    /// didn't answer. Only what is known ends the selection.
    pub fn look(&mut self, devices: &[UsbDevice], attached: Option<&BTreeSet<String>>) -> Found {
        let Some(selected) = self.0.take() else { return Found::Ended(Ended::Stopped) };
        let found = found(&selected, devices, attached);
        if !matches!(found, Found::Ended(_)) {
            self.0 = Some(selected);
        }
        found
    }

    /// What may be shared now, if anything.
    pub fn refresh(
        &mut self,
        devices: &[UsbDevice],
        attached: Option<&BTreeSet<String>>,
    ) -> Option<ReadOnlyInfo> {
        match self.look(devices, attached) {
            Found::Here(info) => Some(info),
            Found::Unknown | Found::Ended(_) => None,
        }
    }
}

fn found(selected: &UsbDevice, devices: &[UsbDevice], attached: Option<&BTreeSet<String>>) -> Found {
    if selected.instance.is_none() || selected.bus == 0 || selected.address == 0 {
        return Found::Ended(Ended::Unreadable);
    }
    let mut matches =
        devices.iter().filter(|device| device.bus == selected.bus && device.address == selected.address);
    if matches.next() != Some(selected) || matches.next().is_some() {
        return Found::Ended(Ended::Gone);
    }
    let Some(attached) = attached else { return Found::Unknown };
    if attached.contains(&selected.qemu_id()) {
        return Found::Ended(Ended::Attached);
    }
    let hex = |id: &str| {
        if id.len() != 4 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(id, 16).ok()
    };
    match (hex(&selected.vendor), hex(&selected.product)) {
        (Some(vendor), Some(product)) => Found::Here(ReadOnlyInfo {
            vendor,
            product,
            interface_classes: selected.interface_classes.clone(),
        }),
        _ => Found::Ended(Ended::Unreadable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Scratch, scratch_context};
    use crate::usb::usb_devices;

    fn unknown() -> UsbDevice {
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        context.usb_devices = scratch.path("usb");
        for (key, value) in [
            ("busnum", "8"),
            ("devnum", "9"),
            ("product", "private name"),
            ("idVendor", "1234"),
            ("idProduct", "5678"),
            ("serial", "private serial"),
        ] {
            scratch.write(&format!("usb/8-5/{key}"), value);
        }
        scratch.write("usb/8-5:1.0/bInterfaceClass", "ff");
        scratch.write("usb/8-5:1.1/bInterfaceClass", "ff");
        usb_devices(&context).pop().unwrap()
    }

    #[test]
    fn unknown_devices_share_only_numeric_info_after_selection() {
        let device = unknown();
        assert!(device.functions.is_empty());
        let devices = std::slice::from_ref(&device);
        let attachments = BTreeSet::new();
        let mut off = ReadOnlySelection::default();
        assert!(off.refresh(devices, Some(&attachments)).is_none());
        let mut share = ReadOnlySelection::select(&device);
        let info = share.refresh(devices, Some(&attachments)).unwrap();
        assert_eq!(
            serde_json::to_value(info).unwrap(),
            serde_json::json!({"vendor":0x1234,"product":0x5678,"interface_classes":[255]})
        );
        share.stop();
        assert!(share.refresh(devices, Some(&attachments)).is_none());
    }

    #[test]
    fn missing_replaced_ambiguous_and_physically_attached_devices_require_reselection() {
        let device = unknown();
        let empty = BTreeSet::new();
        let busy = BTreeSet::from([device.qemu_id()]);
        let single = std::slice::from_ref(&device);
        let replaced = UsbDevice { instance: Some(device.instance.unwrap() + 1), ..device.clone() };
        let duplicate = [device.clone(), device.clone()];
        for (current, attached, why) in [
            (&[][..], None, Ended::Gone),
            (std::slice::from_ref(&replaced), Some(&empty), Ended::Gone),
            (duplicate.as_slice(), Some(&empty), Ended::Gone),
            (single, Some(&busy), Ended::Attached),
        ] {
            let mut share = ReadOnlySelection::select(&device);
            assert_eq!(share.look(current, attached), Found::Ended(why));
            assert!(share.refresh(single, Some(&empty)).is_none());
        }
    }

    #[test]
    fn a_monitor_that_does_not_answer_keeps_the_selection_for_the_next_look() {
        let device = unknown();
        let single = std::slice::from_ref(&device);
        let mut share = ReadOnlySelection::select(&device);
        assert_eq!(share.look(single, None), Found::Unknown);
        assert!(share.refresh(single, None).is_none());
        assert!(share.refresh(single, Some(&BTreeSet::new())).is_some());
        assert_eq!(
            share.look(single, Some(&BTreeSet::from([device.qemu_id()]))),
            Found::Ended(Ended::Attached)
        );
        assert_eq!(share.look(single, None), Found::Ended(Ended::Stopped));
    }

    #[test]
    fn malformed_ids_are_never_sent() {
        let mut device = unknown();
        device.vendor = "ab\n1".into();
        let mut share = ReadOnlySelection::select(&device);
        assert!(share.refresh(&[device], Some(&BTreeSet::new())).is_none());
    }
}
