// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! What an install is made of: the same five steps for a Windows, an Ubuntu and a Debian machine,
//! with each step's words as the install screens say them.

use serde::{Deserialize, Serialize};

use super::ubuntu::Desktop;

/// Which guest is being installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Guest {
    Windows,
    Ubuntu,
    Debian,
    Fedora,
}

impl Guest {
    /// The Linux systems this installs, in the order the install sheet offers them; the first is
    /// the one it starts on.
    pub const LINUX: [Guest; 3] = [Guest::Ubuntu, Guest::Debian, Guest::Fedora];

    pub fn from_name(name: &str) -> Option<Guest> {
        match name {
            "windows" => Some(Guest::Windows),
            "ubuntu" => Some(Guest::Ubuntu),
            "debian" => Some(Guest::Debian),
            "fedora" => Some(Guest::Fedora),
            _ => None,
        }
    }

    /// The word the app sends and `from_name` reads.
    pub fn name(self) -> &'static str {
        match self {
            Guest::Windows => "windows",
            Guest::Ubuntu => "ubuntu",
            Guest::Debian => "debian",
            Guest::Fedora => "fedora",
        }
    }

    /// The system with the release this installs, as a choice names it: "Debian 13". The
    /// releases are those of the downloads (`ubuntu::RELEASE_URL`, `debian::IMAGE_NAME`,
    /// `fedora::RELEASE_URL`).
    pub fn release(self) -> &'static str {
        match self {
            Guest::Windows => "Windows 11",
            Guest::Ubuntu => "Ubuntu 26.04",
            Guest::Debian => "Debian 13",
            Guest::Fedora => "Fedora 45",
        }
    }

    /// The desktops an install of this guest can be given (`Op::Install`'s `desktop`), in the
    /// order the install sheet offers them; none for Windows. Each Linux guest's setup takes
    /// every one: GNOME and Plasma are written for the driver package, weston needs nothing.
    pub fn desktops(self) -> &'static [Desktop] {
        match self {
            Guest::Windows => &[],
            Guest::Ubuntu | Guest::Debian | Guest::Fedora => {
                &[Desktop::Gnome, Desktop::Plasma, Desktop::Weston]
            }
        }
    }

    /// What the guest is called on a screen.
    pub fn title(self) -> &'static str {
        match self {
            Guest::Windows => "Windows",
            Guest::Ubuntu => "Ubuntu",
            Guest::Debian => "Debian",
            Guest::Fedora => "Fedora",
        }
    }

    /// Whether the guest is a Linux one: our driver as a package, a desktop to choose, the
    /// answers on a seed disc for cloud-init.
    pub fn is_linux(self) -> bool {
        matches!(self, Guest::Ubuntu | Guest::Debian | Guest::Fedora)
    }

    /// The `kind` the machine's file gets: what the store and the launcher call this guest.
    pub fn machine_kind(self) -> &'static str {
        match self {
            Guest::Windows => "windows",
            Guest::Ubuntu | Guest::Debian | Guest::Fedora => "linux",
        }
    }
}

/// One thing an install does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Getting the installer: downloaded, or the file the person chose, and checked.
    Fetch,
    /// The machine's folder, its disk, its firmware and its settings.
    MakeDisk,
    /// The guest's own installer, run with no questions.
    InstallSystem,
    /// Our graphics driver, put in the guest.
    InstallDriver,
    /// The machine started on its own disk for the first time, to see it comes up.
    FirstStart,
}

impl Step {
    /// The steps in the order they are done.
    pub const ALL: [Step; 5] =
        [Step::Fetch, Step::MakeDisk, Step::InstallSystem, Step::InstallDriver, Step::FirstStart];

    /// The line for this step on the progress screen. Making the disk is part of installing the
    /// system on a screen, and has none of its own.
    pub fn label(self, guest: Guest) -> Option<String> {
        let title = guest.title();
        match self {
            Step::Fetch => Some(format!("Download {title}")),
            Step::MakeDisk => None,
            Step::InstallSystem => Some(format!("Install {title}")),
            Step::InstallDriver => Some("Install the Guesthouse graphics driver".to_string()),
            Step::FirstStart => Some("First start".to_string()),
        }
    }
}

/// The steps of an install, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub guest: Guest,
    pub steps: Vec<Step>,
}

impl Plan {
    /// Windows, Ubuntu and Debian are plans over the same machine: the same steps, each done its
    /// own way by `steps`.
    pub fn for_guest(guest: Guest) -> Plan {
        Plan { guest, steps: Step::ALL.to_vec() }
    }
}

/// What an install writes on the Mac, in gigabytes. The disk is a sparse file: making it takes
/// no room, and it holds only what the guest writes, so the room an install needs is the
/// downloaded or chosen installer, what the installed system writes and the driver package
/// (under 0.1 GB), with a margin so that the Mac is not left full. The figures are those of a
/// fresh install of each, rounded up.
const WINDOWS_INSTALLER_GB: u64 = 6;
const WINDOWS_SYSTEM_GB: u64 = 25;
const UBUNTU_INSTALLER_GB: u64 = 3;
const UBUNTU_SYSTEM_GB: u64 = 12;
/// Debian's is its cloud image, packed (0.3 GB); unpacked it is the start of the machine's disk.
const DEBIAN_INSTALLER_GB: u64 = 1;
const DEBIAN_SYSTEM_GB: u64 = 12;
/// Fedora's is its qcow2 image (0.6 GB); copied, it is the start of the machine's disk.
const FEDORA_INSTALLER_GB: u64 = 1;
const FEDORA_SYSTEM_GB: u64 = 14;
const INSTALL_MARGIN_GB: u64 = 5;

/// The room an install needs on the Mac before it has fetched anything, in gigabytes: the
/// installer, what the system writes (never more than the disk holds) and the margin. The app
/// counts it the same way (`InstallGuest.spaceNeededGB`) and says separately when the whole disk
/// would not fit.
pub fn space_needed_gb(guest: Guest, disk_gb: u64) -> u64 {
    let installer = match guest {
        Guest::Windows => WINDOWS_INSTALLER_GB,
        Guest::Ubuntu => UBUNTU_INSTALLER_GB,
        Guest::Debian => DEBIAN_INSTALLER_GB,
        Guest::Fedora => FEDORA_INSTALLER_GB,
    };
    installer + space_needed_after_installer_gb(guest, disk_gb)
}

/// What is still needed once the installer is on the Mac, which is when the disk is made: what the
/// system writes and the margin. The installer is already in the free space measured then, so it
/// is not asked for twice.
pub fn space_needed_after_installer_gb(guest: Guest, disk_gb: u64) -> u64 {
    let system = match guest {
        Guest::Windows => WINDOWS_SYSTEM_GB,
        Guest::Ubuntu => UBUNTU_SYSTEM_GB,
        Guest::Debian => DEBIAN_SYSTEM_GB,
        Guest::Fedora => FEDORA_SYSTEM_GB,
    };
    system.min(disk_gb) + INSTALL_MARGIN_GB
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_guests_have_the_same_five_steps_in_order() {
        let windows = Plan::for_guest(Guest::Windows);
        assert_eq!(windows.steps, Plan::for_guest(Guest::Ubuntu).steps);
        assert_eq!(windows.steps, Plan::for_guest(Guest::Debian).steps);
        assert_eq!(windows.steps, Plan::for_guest(Guest::Fedora).steps);
        assert_eq!(windows.steps.len(), 5);
        assert_eq!(windows.steps[0], Step::Fetch);
        assert_eq!(windows.steps[4], Step::FirstStart);
    }

    #[test]
    fn the_screens_words_are_the_designs() {
        assert_eq!(Step::Fetch.label(Guest::Windows).unwrap(), "Download Windows");
        assert_eq!(Step::InstallSystem.label(Guest::Ubuntu).unwrap(), "Install Ubuntu");
        assert_eq!(Step::Fetch.label(Guest::Debian).unwrap(), "Download Debian");
        assert_eq!(
            Step::InstallDriver.label(Guest::Ubuntu).unwrap(),
            "Install the Guesthouse graphics driver"
        );
        assert!(Step::MakeDisk.label(Guest::Windows).is_none());
    }

    #[test]
    fn an_install_needs_what_it_writes_and_not_the_disks_whole_size() {
        assert_eq!(space_needed_gb(Guest::Windows, 64), 36);
        assert_eq!(space_needed_gb(Guest::Ubuntu, 32), 20);
        // A disk bigger or smaller than the system changes it only when it is the smaller.
        assert_eq!(space_needed_gb(Guest::Windows, 256), 36);
        assert_eq!(space_needed_gb(Guest::Ubuntu, 8), 3 + 8 + 5);
        // After the download the installer is on the disk already and is not asked for again.
        assert_eq!(space_needed_after_installer_gb(Guest::Ubuntu, 32), 17);
        assert_eq!(space_needed_after_installer_gb(Guest::Windows, 64), 30);
        assert_eq!(space_needed_gb(Guest::Debian, 32), 1 + 12 + 5);
        assert_eq!(space_needed_gb(Guest::Fedora, 32), 1 + 14 + 5);
    }

    #[test]
    fn debian_is_a_linux_machine_by_its_own_name() {
        assert_eq!(Guest::from_name("debian"), Some(Guest::Debian));
        assert_eq!(Guest::Debian.machine_kind(), "linux");
        assert!(Guest::Debian.is_linux() && Guest::Ubuntu.is_linux() && !Guest::Windows.is_linux());
        assert_eq!(serde_json::to_string(&Guest::Debian).unwrap(), "\"debian\"");
        assert_eq!(Guest::from_name("fedora"), Some(Guest::Fedora));
        assert!(Guest::Fedora.is_linux() && Guest::Fedora.machine_kind() == "linux");
    }

    #[test]
    fn every_guest_is_named_as_it_is_read_and_its_desktops_are_ones_the_install_takes() {
        for guest in [Guest::Windows, Guest::Ubuntu, Guest::Debian, Guest::Fedora] {
            assert_eq!(Guest::from_name(guest.name()), Some(guest));
            assert_eq!(serde_json::to_string(&guest).unwrap(), format!("\"{}\"", guest.name()));
            assert_eq!(guest.release().split(' ').next(), Some(guest.title()));
            assert_eq!(guest.desktops().is_empty(), !guest.is_linux());
            for desktop in guest.desktops() {
                assert_eq!(Desktop::parse(desktop.word()), Some(*desktop));
            }
        }
        assert!(Guest::LINUX.iter().all(|guest| guest.is_linux()));
        assert_eq!(Guest::LINUX[0], Guest::Ubuntu);
        // The releases named are the ones downloaded.
        assert!(super::super::ubuntu::RELEASE_URL.contains("/26.04/"));
        assert!(super::super::debian::IMAGE_NAME.starts_with("debian-13-"));
        assert!(super::super::fedora::RELEASE_URL.contains("/45/"));
    }
}
