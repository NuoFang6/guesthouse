//! Host-only labels. Never change the USB name, a device match or an access decision.
use super::{UsbDevice, sorted_names, sysfs_text, usb_devices};
use crate::context::Context;
use crate::machine::Machine;
use crate::settings::write_json;
use crate::{Failure, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

/// The longest alias, in characters, so it fits a device row.
const ALIAS_MAX_CHARS: usize = 40;
/// A shorter serial is too likely to be shared by other units to tell them apart.
const SERIAL_MIN_BYTES: usize = 4;
/// The longest serial taken to tell units apart.
const SERIAL_MAX_BYTES: usize = 256;
/// The folder in the state folder that holds each machine's aliases, under its id.
const ALIAS_FOLDER: &str = "usb-aliases";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Alias {
    pub text: String,
    pub persistent: bool,
}

pub fn checked_alias(value: &str) -> Result<String> {
    if value.chars().any(guesthouse_basics::text::is_hidden) {
        return Err(Failure::new("Use a single line without hidden controls."));
    }
    let text = value.trim();
    if text.chars().count() > ALIAS_MAX_CHARS {
        return Err(Failure::new(format!("Use at most {ALIAS_MAX_CHARS} characters.")));
    }
    Ok(text.into())
}

/// The folder that holds this machine's aliases.
fn alias_folder(context: &Context, id: &str) -> PathBuf {
    context.paths.state.join(ALIAS_FOLDER).join(id)
}

/// Takes a deleted machine's aliases with it, so a new machine given its id starts with none.
pub fn forget(context: &Context, id: &str) {
    let _ = fs::remove_dir_all(alias_folder(context, id));
}

// Resolve the same sysfs instance twice. Neither bus addresses nor ports alone
// identify a device when it returns. A serial is a naming hint, never a credential.
fn keys(context: &Context, machine: &Machine, devices: &[UsbDevice]) -> BTreeMap<String, PathBuf> {
    let mut groups = BTreeMap::<PathBuf, Vec<String>>::new();
    let root = &context.usb_devices;
    for name in sorted_names(root).into_iter().filter(|n| !n.contains(':')) {
        let folder = root.join(name);
        let Ok(meta) = fs::metadata(&folder) else { continue };
        let Some(device) = devices.iter().find(|d| d.instance == Some(meta.ino())) else { continue };
        let serial = sysfs_text(&folder.join("serial"));
        if serial.len() < SERIAL_MIN_BYTES
            || serial.len() > SERIAL_MAX_BYTES
            || serial.chars().any(char::is_control)
            || serial.bytes().all(|b| b == serial.as_bytes()[0])
            || matches!(
                serial.to_ascii_lowercase().as_str(),
                "none"
                    | "unknown"
                    | "default"
                    | "1234"
                    | "123456"
                    | "12345678"
                    | "123456789"
                    | "1234567890"
                    | "0123456789"
            )
            || fs::metadata(&folder).ok().map(|m| m.ino()) != device.instance
        {
            continue;
        }
        let mut digest = Sha256::new();
        for component in [&machine.id, &device.vendor, &device.product, &serial] {
            digest.update(component.as_bytes());
            digest.update([0]);
        }
        let mut key = String::new();
        for b in digest.finalize() {
            write!(key, "{b:02x}").expect("writing into a string");
        }
        let path = alias_folder(context, &machine.id).join(format!("{key}.json"));
        groups.entry(path).or_default().push(device.qemu_id());
    }
    groups
        .into_iter()
        .filter_map(|(path, ids)| match ids.as_slice() {
            [id] => Some((id.clone(), path)),
            _ => None,
        })
        .collect()
}

pub fn aliases(context: &Context, machine: &Machine, devices: &[UsbDevice]) -> BTreeMap<String, Alias> {
    keys(context, machine, devices)
        .into_iter()
        .map(|(id, path)| {
            let text = fs::read(path)
                .ok()
                .and_then(|data| serde_json::from_slice::<String>(&data).ok())
                .and_then(|name| checked_alias(&name).ok())
                .unwrap_or_default();
            (id, Alias { text, persistent: true })
        })
        .collect()
}

pub fn save_alias(
    context: &Context,
    machine: &Machine,
    selected: &UsbDevice,
    value: &str,
    expected_persistent: bool,
) -> Result<Alias> {
    let text = checked_alias(value)?;
    let devices = usb_devices(context);
    let id = selected.qemu_id();
    let mut matches = devices.iter().filter(|d| d.qemu_id() == id);
    let changed = || Failure::new("The USB device changed. Select it again.");
    if matches.next() != Some(selected) || matches.next().is_some() || selected.instance.is_none() {
        return Err(changed());
    }
    let path = keys(context, machine, &devices).remove(&id);
    if path.is_some() != expected_persistent {
        return Err(changed());
    }
    if let Some(path) = path {
        if text.is_empty() {
            match fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(Failure::new(e.to_string()));
                }
                _ => {}
            }
        } else {
            write_json(&path, &text)?;
        }
    }
    Ok(Alias { text, persistent: expected_persistent })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Scratch, scratch_context};

    fn plug(s: &Scratch, port: &str, addr: &str, serial: &str) {
        for (key, value) in [
            ("busnum", "1"),
            ("devnum", addr),
            ("product", "Sensor"),
            ("idVendor", "1234"),
            ("idProduct", "5678"),
            ("serial", serial),
        ] {
            s.write(&format!("usb/{port}/{key}"), value);
        }
    }
    fn setup(s: &Scratch) -> (Context, Machine) {
        let mut c = scratch_context(s);
        c.usb_devices = s.path("usb");
        c.paths.state = s.path("state");
        (c, Machine::new("desk", "Desk", "/d", "/v"))
    }

    #[test]
    fn aliases_survive_renumbering_on_one_machine_without_exporting_serials() {
        let s = Scratch::new();
        let (c, m) = setup(&s);
        let other = Machine::new("work", "Work", "/d", "/v");
        plug(&s, "1-1", "7", "sample-X734");
        let d = usb_devices(&c).pop().unwrap();
        save_alias(&c, &m, &d, "  Desk sensor  ", true).unwrap();
        let key = keys(&c, &m, std::slice::from_ref(&d)).remove(&d.qemu_id()).unwrap();
        assert!(key.starts_with(alias_folder(&c, &m.id)));
        assert!(!key.display().to_string().contains("X734"));
        assert_eq!(fs::read_to_string(&key).unwrap().trim(), "\"Desk sensor\"");
        assert!(aliases(&c, &other, std::slice::from_ref(&d))[&d.qemu_id()].text.is_empty());
        fs::rename(s.path("usb/1-1"), s.path("usb/1-3")).unwrap();
        plug(&s, "1-3", "14", "sample-X734");
        let devices = usb_devices(&c);
        assert_eq!(aliases(&c, &m, &devices)["usb-1-14"].text, "Desk sensor");
        assert!(save_alias(&c, &m, &d, "Wrong", true).is_err());
        save_alias(&c, &m, &devices[0], " ", true).unwrap();
        assert!(!key.exists());
    }

    #[test]
    fn absent_placeholder_and_duplicate_serials_keep_labels_temporary() {
        let s = Scratch::new();
        let (c, m) = setup(&s);
        for (port, addr, serial) in
            [("1-1", "2", ""), ("1-2", "3", "000000"), ("1-3", "4", "unit-019"), ("1-4", "5", "unit-019")]
        {
            plug(&s, port, addr, serial);
        }
        let devices = usb_devices(&c);
        assert!(aliases(&c, &m, &devices).is_empty());
        for device in devices {
            let name = save_alias(&c, &m, &device, "Local", false).unwrap();
            assert_eq!(name.text, "Local");
            assert!(!name.persistent);
            assert!(save_alias(&c, &m, &device, "Local", true).is_err());
        }
        assert!(!c.paths.state.join(ALIAS_FOLDER).exists());
    }

    #[test]
    fn aliases_accept_local_languages_and_refuse_hidden_characters_and_long_names() {
        assert_eq!(checked_alias("  Micrófono 🎙  ").unwrap(), "Micrófono 🎙");
        let long = "X".repeat(ALIAS_MAX_CHARS + 1);
        for bad in ["abc\nAttach", "a\u{202e}b", "a\u{200b}b", "\0", &long] {
            assert!(checked_alias(bad).is_err());
        }
    }
}
