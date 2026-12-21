// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! USB host device enumeration (`system_profiler`) and QMP `usb-host` hot-plugging.

use crate::{control, store};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

const QEMU_USB_TYPE: &str = "child<usb-host>";
const QEMU_USB_BUS: &str = "xhci.0";
const QMP_SOCKET: &str = "qmp.sock";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsbDevice {
    pub id: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub vendor_hex: String,
    pub product_hex: String,
    pub name: String,
    pub manufacturer: Option<String>,
    pub serial: Option<String>,
    pub location_id: String,
    pub roles: Vec<String>,
    pub attached: bool,
}

fn str_field<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_str)).map(str::trim).filter(|s| !s.is_empty())
}

fn parse_hex_u16(raw: &str) -> Option<u16> {
    let token = raw.split_whitespace().next()?;
    let hex = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X"))?;
    u16::from_str_radix(hex, 16).ok()
}

fn clean_id_part(raw: &str) -> String {
    raw.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

fn make_qemu_id(vendor_hex: &str, product_hex: &str, location: &str, seen: &mut HashSet<String>) -> String {
    let loc_token = clean_id_part(location.split('/').next().unwrap_or(""));
    let loc_suffix: String =
        if loc_token.is_empty() { "0".to_owned() } else { loc_token.chars().take(12).collect() };
    let base = format!("usb-{vendor_hex}-{product_hex}-{loc_suffix}");
    let base: String = base.chars().take(32).collect();
    if seen.insert(base.clone()) {
        return base;
    }
    for n in 2.. {
        let candidate = format!("{base}-{n}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

fn infer_roles(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let mut roles = Vec::new();
    for (needle, role) in [
        ("keyboard", "keyboard"),
        ("mouse", "mouse"),
        ("trackpad", "mouse"),
        ("audio", "sound"),
        ("headset", "sound"),
        ("microphone", "sound"),
        ("speaker", "sound"),
        ("mass storage", "disk"),
        ("flash drive", "disk"),
        ("card reader", "disk"),
        ("ssd", "disk"),
        ("bluetooth", "wireless"),
        ("wi-fi", "wireless"),
    ] {
        if lower.contains(needle) && !roles.iter().any(|r| r == role) {
            roles.push(role.to_owned());
        }
    }
    roles
}

fn is_hub(name: &str, has_children: bool, obj: &serde_json::Map<String, Value>) -> bool {
    if obj.get("bDeviceClass").and_then(Value::as_str) == Some("09") {
        return true;
    }
    has_children && name.to_ascii_lowercase().contains("hub")
}

fn walk_items(items: &[Value], seen_ids: &mut HashSet<String>, out: &mut Vec<UsbDevice>) {
    for item in items {
        let Some(obj) = item.as_object() else { continue };
        let children = obj.get("_items").and_then(Value::as_array);
        let name = str_field(obj, &["_name"]).unwrap_or("USB Device");
        if let (Some(vid_raw), Some(pid_raw)) = (
            str_field(obj, &["USBDeviceKeyVendorID", "vendor_id"]),
            str_field(obj, &["USBDeviceKeyProductID", "product_id"]),
        ) && !is_hub(name, children.is_some(), obj)
            && let (Some(vendor_id), Some(product_id)) = (parse_hex_u16(vid_raw), parse_hex_u16(pid_raw))
        {
            let vendor_hex = format!("{vendor_id:04x}");
            let product_hex = format!("{product_id:04x}");
            let location_id =
                str_field(obj, &["USBKeyLocationID", "location_id"]).unwrap_or("0x0").to_owned();
            let id = make_qemu_id(&vendor_hex, &product_hex, &location_id, seen_ids);
            let manufacturer = str_field(obj, &["USBDeviceKeyVendorName", "manufacturer"]).map(str::to_owned);
            let serial = str_field(obj, &["USBDeviceKeySerialNumber", "serial_num"]).map(str::to_owned);
            out.push(UsbDevice {
                id,
                vendor_id,
                product_id,
                vendor_hex,
                product_hex,
                name: name.to_owned(),
                manufacturer,
                serial,
                location_id,
                roles: infer_roles(name),
                attached: false,
            });
        }
        if let Some(sub) = children {
            walk_items(sub, seen_ids, out);
        }
    }
}

/// Parses `system_profiler SPUSBHostDataType -json` or `SPUSBDataType -json` output.
pub fn parse_system_profiler_json(json_text: &str) -> Result<Vec<UsbDevice>, String> {
    let root: Value =
        serde_json::from_str(json_text).map_err(|e| format!("Invalid USB device list JSON: {e}"))?;
    let mut devices = Vec::new();
    let mut seen_ids = HashSet::new();
    for key in ["SPUSBHostDataType", "SPUSBDataType"] {
        if let Some(items) = root.get(key).and_then(Value::as_array) {
            walk_items(items, &mut seen_ids, &mut devices);
        }
    }
    Ok(devices)
}

/// Enumerates host USB devices via macOS `system_profiler`.
pub fn list_host_devices() -> Result<Vec<UsbDevice>, String> {
    for data_type in ["SPUSBHostDataType", "SPUSBDataType"] {
        let output = crate::environment::Child::Tool
            .command("/usr/sbin/system_profiler")
            .args([data_type, "-json"])
            .output()
            .map_err(|e| format!("Could not list USB devices: {e}"))?;
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let list = parse_system_profiler_json(&text)?;
        if !list.is_empty() {
            return Ok(list);
        }
    }
    Ok(Vec::new())
}

/// IDs of `usb-host` devices currently attached to the running VM on `qmp_socket`.
pub fn attached_ids(qmp_socket: &Path) -> BTreeSet<String> {
    let Ok(reply) = control::call(qmp_socket, "qom-list", Some(json!({ "path": "/machine/peripheral" })))
    else {
        return BTreeSet::new();
    };
    reply
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|entry| entry.get("type").and_then(Value::as_str) == Some(QEMU_USB_TYPE))
                .filter_map(|entry| entry.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Lists host USB devices and marks any currently attached to machine `id`.
pub fn list_for_machine(machines: &Path, id: &str) -> Result<Vec<UsbDevice>, String> {
    store::find(machines, id)?;
    let run = store::run_folder(machines, id);
    let attached = if crate::vmm::detect_kind(&run) == crate::vmm::VmmKind::GuesthouseVmm {
        let sock = run.join(crate::vmm::VmmKind::GuesthouseVmm.control_socket_name());
        crate::vmm::native::NativeControl::new(sock)
            .usb_list()
            .map(|ids| ids.into_iter().collect())
            .unwrap_or_default()
    } else {
        attached_ids(&run.join(QMP_SOCKET))
    };
    let mut devices = list_host_devices()?;
    for dev in &mut devices {
        dev.attached = attached.contains(&dev.id);
    }
    Ok(devices)
}

pub fn valid_device_id(id: &str) -> bool {
    id.starts_with("usb-") && id.len() <= 48 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Attaches a host USB device (by vendor/product ID) to running machine `id` over QMP.
pub fn attach(
    machines: &Path,
    id: &str,
    vendor_id: u16,
    product_id: u16,
    device_id: &str,
) -> Result<(), String> {
    store::find(machines, id)?;
    if !valid_device_id(device_id) {
        return Err("Invalid USB device identifier.".to_owned());
    }
    let run = store::run_folder(machines, id);
    if crate::vmm::detect_kind(&run) == crate::vmm::VmmKind::GuesthouseVmm {
        let sock = run.join(crate::vmm::VmmKind::GuesthouseVmm.control_socket_name());
        return crate::vmm::native::NativeControl::new(sock)
            .usb_attach(device_id, vendor_id, product_id)
            .map_err(|e| format!("Could not attach USB device: {e}"));
    }
    let qmp = run.join(QMP_SOCKET);
    control::call(
        &qmp,
        "device_add",
        Some(json!({
            "driver": "usb-host",
            "id": device_id,
            "bus": QEMU_USB_BUS,
            "vendorid": vendor_id,
            "productid": product_id,
        })),
    )
    .map(|_| ())
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("'usb-host' is not a valid device") || msg.contains("Parameter 'driver' expects") {
            "This QEMU build does not have USB passthrough enabled (rebuild qemu/mac/build.sh with libusb-1.0).".to_owned()
        } else {
            format!("Could not attach USB device: {msg}")
        }
    })
}

/// Detaches USB device `device_id` from running machine `id` over QMP.
pub fn detach(machines: &Path, id: &str, device_id: &str) -> Result<(), String> {
    store::find(machines, id)?;
    if !valid_device_id(device_id) {
        return Err("Invalid USB device identifier.".to_owned());
    }
    let run = store::run_folder(machines, id);
    if crate::vmm::detect_kind(&run) == crate::vmm::VmmKind::GuesthouseVmm {
        let sock = run.join(crate::vmm::VmmKind::GuesthouseVmm.control_socket_name());
        return crate::vmm::native::NativeControl::new(sock)
            .usb_detach(device_id)
            .map_err(|e| format!("Could not detach USB device: {e}"));
    }
    let qmp = run.join(QMP_SOCKET);
    control::call(&qmp, "device_del", Some(json!({ "id": device_id })))
        .map(|_| ())
        .map_err(|e| format!("Could not detach USB device: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gh-usb-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    #[test]
    fn parses_modern_and_legacy_system_profiler_json_skipping_hubs() {
        let json = r#"{
          "SPUSBHostDataType": [
            {
              "_name": "USB 3.1 Bus",
              "USBKeyLocationID": "0x01000000",
              "_items": [
                {
                  "_name": "USB3.1 Hub",
                  "USBDeviceKeyVendorID": "0x2109",
                  "USBDeviceKeyProductID": "0x0822",
                  "USBKeyLocationID": "0x01200000",
                  "_items": [
                    {
                      "_name": "SanDisk Extreme Pro",
                      "USBDeviceKeyVendorID": "0x0781",
                      "USBDeviceKeyProductID": "0x5581",
                      "USBDeviceKeyVendorName": "SanDisk",
                      "USBDeviceKeySerialNumber": "4C53000123",
                      "USBKeyLocationID": "0x01210000"
                    }
                  ]
                },
                {
                  "_name": "Magic Keyboard",
                  "USBDeviceKeyVendorID": "0x05ac",
                  "USBDeviceKeyProductID": "0x0322",
                  "USBKeyLocationID": "0x01100000"
                }
              ]
            }
          ]
        }"#;
        let devs = parse_system_profiler_json(json).unwrap();
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].name, "SanDisk Extreme Pro");
        assert_eq!(devs[0].vendor_hex, "0781");
        assert_eq!(devs[0].product_hex, "5581");
        assert_eq!(devs[0].id, "usb-0781-5581-0x01210000");
        assert_eq!(devs[1].roles, vec!["keyboard"]);
    }

    #[test]
    fn qmp_attached_attach_detach_and_missing_libusb_error() {
        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "win");
        fs::create_dir_all(machines.join("win")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("win/machine.json"),
            r#"{"name":"Windows 11","kind":"windows","cores":4,"memory_mb":4096,"disk":"win.img"}"#,
        )
        .unwrap();

        let sock = run.join(QMP_SOCKET);
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            for idx in 0..4 {
                let (stream, _) = listener.accept().unwrap();
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                writeln!(writer, r#"{{"QMP":{{"version":{{}},"capabilities":[]}}}}"#).unwrap();
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                writeln!(writer, r#"{{"return":{{}}}}"#).unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                match idx {
                    0 => {
                        assert_eq!(req["execute"], "qom-list");
                        writeln!(
                            writer,
                            r#"{{"return":[{{"name":"usb-0781-5581-0x1","type":"child<usb-host>"}}]}}"#
                        )
                        .unwrap();
                    }
                    1 => {
                        assert_eq!(req["execute"], "device_add");
                        assert_eq!(req["arguments"]["driver"], "usb-host");
                        writeln!(writer, r#"{{"return":{{}}}}"#).unwrap();
                    }
                    2 => {
                        assert_eq!(req["execute"], "device_del");
                        writeln!(writer, r#"{{"return":{{}}}}"#).unwrap();
                    }
                    _ => {
                        writeln!(
                            writer,
                            r#"{{"error":{{"class":"GenericError","desc":"'usb-host' is not a valid device model name"}}}}"#
                        )
                        .unwrap();
                    }
                }
            }
        });

        assert!(attached_ids(&sock).contains("usb-0781-5581-0x1"));
        attach(&machines, "win", 0x0781, 0x5581, "usb-0781-5581-0x1").unwrap();
        detach(&machines, "win", "usb-0781-5581-0x1").unwrap();
        let err = attach(&machines, "win", 0x0781, 0x5581, "usb-0781-5581-0x1").unwrap_err();
        assert!(err.contains("libusb-1.0"), "{err}");
        server.join().unwrap();
    }

    #[test]
    fn native_vmm_usb_attach_detach_and_list_use_vmm_sock() {
        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "native");
        fs::create_dir_all(machines.join("native")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("native/machine.json"),
            r#"{"name":"Native","kind":"linux","cores":2,"memory_mb":1024,"disk":"disk.img"}"#,
        )
        .unwrap();
        fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();

        let sock = run.join(crate::vmm::VmmKind::GuesthouseVmm.control_socket_name());
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            for idx in 0..3 {
                let (stream, _) = listener.accept().unwrap();
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                match idx {
                    0 => {
                        assert_eq!(req["op"], "usb_attach");
                        assert_eq!(req["device_id"], "usb-0781-5581-0x1");
                        assert_eq!(req["vendor_id"], 0x0781);
                        assert_eq!(req["product_id"], 0x5581);
                        writeln!(writer, r#"{{"ok":true}}"#).unwrap();
                    }
                    1 => {
                        assert_eq!(req["op"], "usb_list");
                        writeln!(writer, r#"{{"ok":true,"devices":["usb-0781-5581-0x1"]}}"#).unwrap();
                    }
                    _ => {
                        assert_eq!(req["op"], "usb_detach");
                        assert_eq!(req["device_id"], "usb-0781-5581-0x1");
                        writeln!(writer, r#"{{"ok":true}}"#).unwrap();
                    }
                }
            }
        });

        attach(&machines, "native", 0x0781, 0x5581, "usb-0781-5581-0x1").unwrap();
        let ids = crate::vmm::native::NativeControl::new(sock).usb_list().unwrap();
        assert_eq!(ids, vec!["usb-0781-5581-0x1"]);
        detach(&machines, "native", "usb-0781-5581-0x1").unwrap();
        server.join().unwrap();
    }
}
