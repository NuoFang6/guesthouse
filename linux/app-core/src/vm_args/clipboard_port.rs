//! The clipboard's serial port in a Linux guest: a virtio-serial device with one port, whose host
//! end QEMU listens for on a socket in the run folder. The guest's clipboard helper opens
//! `/dev/virtio-ports/com.ruxn.guesthouse.clipboard` and speaks `guesthouse-clipboard-core` JSON
//! lines with `guesthouse-screen`.

use super::arguments::words;
use super::{Boot, VmPlan};

/// QEMU listens here, in the run folder, for the screen viewer.
pub const CLIPBOARD_SOCKET: &str = "clipboard.sock";
/// QEMU's name for the socket chardev.
pub const CLIPBOARD_CHARDEV: &str = "clipboard";
/// The port's name in the guest (`/dev/virtio-ports/com.ruxn.guesthouse.clipboard`), matching the
/// Mac host's Linux guest clipboard port.
pub const CLIPBOARD_PORT_NAME: &str = "com.ruxn.guesthouse.clipboard";
const CLIPBOARD_SERIAL_DEVICE: &str = "clipboard-serial";
/// Dedicated PCI slot beside `agent-serial` (`0x1d`) so existing guest devices never move.
const CLIPBOARD_SERIAL_SLOT: &str = "0x1e";

impl VmPlan {
    /// Linux guests (managed Ubuntu and user-installed Linux/plain VMs).
    pub(super) fn has_clipboard_port(&self) -> bool {
        matches!(self.boot, Boot::Ubuntu(_) | Boot::OwnLinux { .. } | Boot::Plain { .. })
    }

    pub(super) fn clipboard_port_arguments(&self) -> Vec<String> {
        if !self.has_clipboard_port() {
            return Vec::new();
        }
        words(&[
            "-device",
            &format!(
                "virtio-serial-pci,id={CLIPBOARD_SERIAL_DEVICE},bus=pcie.0,addr={CLIPBOARD_SERIAL_SLOT}"
            ),
            "-chardev",
            &self.listening_socket(CLIPBOARD_CHARDEV, CLIPBOARD_SOCKET),
            "-device",
            &format!(
                "virtserialport,bus={CLIPBOARD_SERIAL_DEVICE}.0,chardev={CLIPBOARD_CHARDEV},name={CLIPBOARD_PORT_NAME}"
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Kind, Machine};
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};
    use crate::vm_args::UbuntuBoot;
    use std::path::PathBuf;

    fn arguments(machine: &Machine, boot: Boot) -> Vec<String> {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        VmPlan::new(&context, machine, boot, slots::first(), 0).qemu_arguments()
    }

    fn has_port(arguments: &[String]) -> bool {
        arguments.iter().any(|word| word.contains(CLIPBOARD_PORT_NAME))
    }

    #[test]
    fn linux_and_plain_guests_get_the_clipboard_port_and_windows_does_not() {
        let win = Machine::new("win", "Win", "/m/disk.qcow2", "/m/vars.fd");
        assert!(!has_port(&arguments(&win, Boot::Gpu)));

        let ubuntu = Machine { kind: Kind::Linux, ..win.clone() };
        let no_gpu = Boot::Ubuntu(UbuntuBoot::NoGpu { reason_file: PathBuf::from("/r/reason") });
        assert!(has_port(&arguments(&ubuntu, no_gpu)));

        let plain = Machine { kind: Kind::Plain, ..win };
        assert!(has_port(&arguments(&plain, Boot::Plain { iso: String::new() })));
    }

    #[test]
    fn the_clipboard_port_uses_its_own_slot_and_socket() {
        let ubuntu = Machine { kind: Kind::Linux, ..Machine::new("ubuntu", "Ubuntu", "/m/disk.qcow2", "") };
        let args =
            arguments(&ubuntu, Boot::Ubuntu(UbuntuBoot::NoGpu { reason_file: PathBuf::from("/r/reason") }));
        let devices: Vec<&String> =
            args.windows(2).filter(|pair| pair[0] == "-device").map(|pair| &pair[1]).collect();
        let at = format!("addr={CLIPBOARD_SERIAL_SLOT}");
        let in_slot: Vec<&&String> = devices.iter().filter(|d| d.contains(&at)).collect();
        assert_eq!(in_slot.len(), 1, "{in_slot:?}");
        assert!(in_slot[0].starts_with("virtio-serial-pci,"));
        let chardev = args.iter().find(|w| w.starts_with("socket,id=clipboard,")).unwrap();
        assert!(chardev.contains(&format!("/{CLIPBOARD_SOCKET},server=on,wait=off")), "{chardev}");
    }
}
