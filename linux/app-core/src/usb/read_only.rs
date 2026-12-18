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
    /// Sent only with separate consent for this selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

/// One explicit selection for a single VM session. Drop it on VM shutdown.
/// A disconnect or changed binding permanently invalidates this selection.
#[derive(Debug, Default)]
pub struct ReadOnlySelection(Option<(UsbDevice, Option<String>)>);

impl ReadOnlySelection {
    pub fn select(device: &UsbDevice) -> Self {
        Self(Some((device.clone(), None)))
    }

    /// The caller must ask each time. Do not load this permission from the alias file.
    pub fn select_with_alias(device: &UsbDevice, alias: &str) -> crate::Result<Self> {
        let name = super::alias::checked_alias(alias)?;
        Ok(Self(Some((device.clone(), (!name.is_empty()).then_some(name)))))
    }

    pub fn stop(&mut self) {
        self.0 = None;
    }

    /// Use a fresh inventory and the physical attachments for this VM.
    /// An unavailable inventory or unknown attachment state must stop the share.
    pub fn refresh(
        &mut self,
        devices: &[UsbDevice],
        attached: Option<&BTreeSet<String>>,
    ) -> Option<ReadOnlyInfo> {
        let (selected, alias) = self.0.take()?;
        let id = selected.qemu_id();
        if selected.instance.is_none()
            || selected.bus == 0
            || selected.address == 0
            || attached?.contains(&id)
        {
            return None;
        }
        let mut matches =
            devices.iter().filter(|device| device.bus == selected.bus && device.address == selected.address);
        if matches.next()? != &selected || matches.next().is_some() {
            return None;
        }
        let hex = |id: &str| {
            if id.len() != 4 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u16::from_str_radix(id, 16).ok()
        };
        let info = ReadOnlyInfo {
            vendor: hex(&selected.vendor)?,
            product: hex(&selected.product)?,
            interface_classes: selected.interface_classes.clone(),
            alias: alias.clone(),
        };
        self.0 = Some((selected, alias));
        Some(info)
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
        for (current, attached) in [
            (&[][..], Some(&empty)),
            (std::slice::from_ref(&replaced), Some(&empty)),
            (duplicate.as_slice(), Some(&empty)),
            (single, Some(&busy)),
            (single, None),
        ] {
            let mut share = ReadOnlySelection::select(&device);
            assert!(share.refresh(current, attached).is_none());
            assert!(share.refresh(single, Some(&empty)).is_none());
        }
    }

    #[test]
    fn malformed_ids_are_never_sent() {
        let mut device = unknown();
        device.vendor = "ab\n1".into();
        let mut share = ReadOnlySelection::select(&device);
        assert!(share.refresh(&[device], Some(&BTreeSet::new())).is_none());
    }
}
