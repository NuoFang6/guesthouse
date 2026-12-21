//! What a plugin may ask Guesthouse for. Each is a thing Guesthouse does for the plugin, with checks of
//! its own, and none hands out what Guesthouse keeps to itself: the guest agent and its token, the
//! helpers' keys, QEMU's monitor, a machine's file or the daemon's environment. The list only grows,
//! and a word this build doesn't know is refused with its name, never dropped.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    /// The machine's lifecycle, as it happens.
    Events,
    /// The guest's screen, as a mirror of the machine's frames.
    WatchScreen,
    /// The serial and TCP ports the manifest declares, between the plugin and its program in the guest.
    GuestPort,
    /// The manifest's Windows payload, installed, kept current and removed by Guesthouse.
    GuestInstall,
    /// The machine's virtual CPUs moved between this PC's cores.
    MoveVcpus,
    /// The USB devices the manifest lists, given to the machine and taken back.
    UsbDevices,
    /// The machine's screen window opened, or made to fill a monitor.
    ShowScreen,
    /// Receive the metadata of a USB group explicitly selected for this connection.
    UsbProvider,
    /// Read the host's RAM figures and any figures reported inside this machine.
    MemoryStatus,
}

impl Capability {
    pub const ALL: [Self; 9] = [
        Self::Events,
        Self::WatchScreen,
        Self::GuestPort,
        Self::GuestInstall,
        Self::MoveVcpus,
        Self::UsbDevices,
        Self::ShowScreen,
        Self::UsbProvider,
        Self::MemoryStatus,
    ];

    /// The word a manifest and the link use for it.
    pub fn word(self) -> &'static str {
        match self {
            Self::MemoryStatus => "memory-status",
            Self::Events => "events",
            Self::WatchScreen => "watch-screen",
            Self::GuestPort => "guest-port",
            Self::GuestInstall => "guest-install",
            Self::MoveVcpus => "move-vcpus",
            Self::UsbDevices => "usb-devices",
            Self::ShowScreen => "show-screen",
            Self::UsbProvider => "usb-provider",
        }
    }

    pub fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|capability| capability.word() == word)
    }

    /// What the user lets the plugin do, as the end of a sentence that starts with the plugin's name.
    /// The manifest's own lists (its ports, devices and payload) are said apart, in `consent`.
    pub fn what_it_may_do(self) -> &'static str {
        match self {
            Self::UsbProvider => "receives USB IDs and interface classes for a group you choose",
            Self::MemoryStatus => "reads RAM figures for this PC and the guest",
            Self::Events => "sees when the machine starts, restarts and stops",
            Self::WatchScreen => "sees the guest's screen",
            Self::GuestPort => "can talk to its own program in the guest",
            Self::GuestInstall => "installs its own program in Windows",
            Self::MoveVcpus => "moves the machine's virtual CPUs between this PC's cores",
            Self::UsbDevices => "gives the machine USB devices from its list, and takes them back",
            Self::ShowScreen => "opens the machine's screen, and can make it fill a monitor",
        }
    }

    /// Whether only the plugin's program on this PC can use it. A plugin with no program has only
    /// what Guesthouse does for it by itself, which is its payload in the guest.
    pub fn needs_a_program(self) -> bool {
        self != Self::GuestInstall
    }
}
