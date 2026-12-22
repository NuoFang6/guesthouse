//! The host's drives a guest has beside its disk, on the controller's free ports.

use super::arguments::{SYSTEM_NODE, words};
use super::disk_node::{Cache, DiskOptions, disk_node};
use super::{Boot, VmPlan};
use crate::host_drives::FIRST_DRIVE_FD;
use crate::machine::{Drive, ExtraDisk, Machine};
use crate::text::qemu_value;

/// The disk has the controller's first port, and the two discs the next two.
const FIRST_FREE_PORT: usize = 3;
const CONTROLLER: &str = "ahci";
/// A macOS guest's controller, where OpenCore, the disk and the installer have ports 2 to 4.
const MACOS_CONTROLLER: &str = "sata";
const MACOS_FIRST_FREE_PORT: usize = 5;
/// Returns a direct `host_device` blockdev specification for `node_name`.
fn host_device_node(node_name: &str, filename: &str) -> String {
    format!("driver=host_device,node-name={node_name},filename={filename},cache.direct=on,discard=unmap")
}

/// Builds an NBD blockdev specification backed by a pre-opened socket fd.
fn partitions_node(node_name: &str, fd: i32) -> String {
    format!("driver=nbd,node-name={node_name},server.type=fd,server.str={fd}")
}

fn supports_extra_drives(machine: &Machine, boot: &Boot) -> bool {
    let has_controller =
        matches!(boot, Boot::Plain { .. } | Boot::Gpu | Boot::OwnLinux { .. } | Boot::Macos(_));
    !machine.installing && has_controller
}

impl VmPlan {
    /// The drives this start gives the guest. Not during an install, so Windows setup can't offer a
    /// drive of the host's as a place to put Windows. Ubuntu's machine line has no controller for them.
    pub(super) fn drives_for(machine: &Machine, boot: &Boot) -> Vec<Drive> {
        if supports_extra_drives(machine, boot) { machine.drives.clone() } else { Vec::new() }
    }

    /// Extra virtual disks (`qcow2`), attached beside `drives` on the controller's free ports.
    pub(super) fn extra_disks_for(machine: &Machine, boot: &Boot) -> Vec<ExtraDisk> {
        if supports_extra_drives(machine, boot) { machine.extra_disks.clone() } else { Vec::new() }
    }

    /// Every drive the app hands QEMU open, from [`FIRST_DRIVE_FD`] on: the one the machine starts from
    /// first, if any, then those beside its disk.
    pub fn opened_drives(&self) -> Vec<Drive> {
        let system = self.system_drive.iter().map(|system| system.start.drive.clone());
        system.chain(self.drives.iter().cloned()).collect()
    }

    /// The node of the disk the guest starts from: the machine's image, or the drive in its place.
    pub(super) fn system_node(&self) -> Vec<String> {
        match &self.system_drive {
            Some(system) => self.drive_node(SYSTEM_NODE, &system.start.drive, 0, &self.system_drive_note()),
            None => {
                let how = DiskOptions { discard: true, cache: Some(self.disk_cache()) };
                let image = disk_node(SYSTEM_NODE, &self.disk, &self.disk_chain(), how);
                vec!["-blockdev".to_owned(), image]
            }
        }
    }

    /// The node named `name` for `drive`, which is at `at` in [`VmPlan::opened_drives`], as QEMU's
    /// words. A whole drive is a file the app handed over, which QEMU finds in a set of its own by
    /// number, or for a QEMU the app didn't start, a path. Some of its partitions are a socket. `note`
    /// goes on the drive's descriptor.
    fn drive_node(&self, name: &str, drive: &Drive, at: usize, note: &str) -> Vec<String> {
        let fd = FIRST_DRIVE_FD + at as i32;
        if !drive.partitions.is_empty() {
            return words(&["-blockdev", &partitions_node(name, fd)]);
        }
        if let Some(folder) = &self.drives_by_path {
            let file = qemu_value(&folder.join(&drive.id).to_string_lossy());
            return words(&["-blockdev", &host_device_node(name, &file)]);
        }
        let file = format!("/dev/fdset/{fd}");
        words(&["-add-fd", &format!("fd={fd},set={fd}{note}"), "-blockdev", &host_device_node(name, &file)])
    }

    /// Each drive as [`VmPlan::drive_node`] makes it. Extra virtual disks follow on the remaining ports.
    /// Last in the line, so every device a guest was installed with keeps its place.
    pub(super) fn drive_arguments(&self) -> Vec<String> {
        let mut arguments = Vec::new();
        let (controller, first_port) = match &self.boot {
            Boot::Macos(_) => (MACOS_CONTROLLER, MACOS_FIRST_FREE_PORT),
            _ => (CONTROLLER, FIRST_FREE_PORT),
        };
        // These are the last of the opened drives, after the one the machine starts from.
        let first_opened = self.opened_drives().len() - self.drives.len();
        for (at, drive) in self.drives.iter().enumerate() {
            let number = at + 1;
            let device = format!("ide-hd,bus={controller}.{},drive=drive{number}", first_port + at);
            arguments.extend(self.drive_node(&format!("drive{number}"), drive, first_opened + at, ""));
            arguments.extend(words(&["-device", &device]));
        }
        let options = DiskOptions { cache: Some(Cache::Writeback), discard: true };
        for (at, disk) in self.extra_disks.iter().enumerate() {
            let number = at + 1;
            let node_name = format!("extra{number}");
            let port = first_port + self.drives.len() + at;
            let node = disk_node(&node_name, &disk.path, &[], options);
            let device = format!("ide-hd,bus={controller}.{port},drive={node_name}");
            arguments.extend(words(&["-blockdev", &node, "-device", &device]));
        }
        arguments
    }
}
