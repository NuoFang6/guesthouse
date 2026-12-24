//! Setting up the system a drive machine starts from (Windows host, "Start from a drive") so it
//! draws with the host's card: whether it can be (`check`), how it boots (`entry`, with what its GRUB
//! image carries from `grub_image`), the disk its one setup boot starts from (`setup_disk`), and the
//! changes in words (`plan`). All of it is text from text, so it builds and is tested anywhere;
//! reading the EFI partition and making the disk is `windows::drive_setup`. The EFI partition is
//! only ever read.
//! The setup itself is `guest/linux/drive/drive-setup.sh`, and its undo `drive-remove.sh`.

pub mod check;
pub mod entry;
pub mod files;
pub mod grub_image;
pub mod plan;
pub mod setup_disk;

/// The files the setup's disk holds for the guest, by their path on it, from this build.
pub const SCRIPTS: [(&str, &str); 7] = [
    ("drive-setup.sh", include_str!("../../guest/linux/drive/drive-setup.sh")),
    ("drive-remove.sh", include_str!("../../guest/linux/drive/drive-remove.sh")),
    ("drive-manifest.sh", include_str!("../../guest/linux/drive/drive-manifest.sh")),
    ("guest-mode.sh", include_str!("../../guest/linux/drive/guest-mode.sh")),
    ("guesthouse-guest-mode.service", include_str!("../../guest/linux/drive/guesthouse-guest-mode.service")),
    (
        "guesthouse-drive-presenter.service",
        include_str!("../../guest/linux/drive/guesthouse-drive-presenter.service"),
    ),
    ("drive-setup.list", plan::LIST),
];

/// The script the setup's boot runs, as `setup_disk::BOOTSTRAP` on the setup's disk.
pub const BOOTSTRAP_SCRIPT: &str = include_str!("../../guest/linux/drive/setup-boot.sh");

/// The setup disk's label, which the guest's scripts look for.
pub const SETUP_LABEL: &str = "GHSETUP";

#[cfg(test)]
mod boot_tests;
#[cfg(test)]
mod tests;
