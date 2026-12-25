//! What an Arch guest's files disk holds besides the scripts every release shares. Arch's ISO has no
//! installer, and boots with systemd-boot, which loads only from its own partition: so the files
//! disk gets systemd-boot as its fallback loader, the live system's kernel and initramfs, and an entry
//! that starts them with the ISO's own search for its root. The live system's cloud-init reads
//! `user-data` from the files disk (its label, CIDATA) and runs Guesthouse's install of Arch.

pub const INSTALLER_KERNEL: &str = r"arch\boot\x86_64\vmlinuz-linux";
pub const INSTALLER_INITRD: &str = r"arch\boot\x86_64\initramfs-linux.img";
/// systemd-boot on the ISO, and where it goes on the files disk.
pub const LOADER: (&str, &str) = (r"EFI\BOOT\BOOTx64.EFI", r"EFI\BOOT\BOOTX64.EFI");
/// The kernel and initramfs on the files disk, beside the loader.
pub const KERNEL_COPY: &str = r"arch\vmlinuz-linux";
pub const INITRD_COPY: &str = r"arch\initramfs-linux.img";
/// The ISO's own entry, whose options say how the live system finds the ISO.
pub const ISO_ENTRY: &str = r"loader\entries\01-archiso-linux.conf";
pub const LOADER_CONF: (&str, &str) = (r"loader\loader.conf", "default guesthouse.conf\ntimeout 0\n");
pub const ENTRY: &str = r"loader\entries\guesthouse.conf";
pub const USER_DATA: &str = include_str!("../../guest/arch/user-data");
pub const INSTALL: (&str, &str) =
    (r"guesthouse\arch-install.sh", include_str!("../../guest/arch/install.sh"));
/// A rolling release has no number: its desktop files are built on the guest as it installs.
pub const RELEASE: &str = "rolling";

/// The entry that starts the live system from the files disk: the ISO's own options (how it finds
/// the ISO, `archisobasedir=arch archisosearchuuid=...`), with its console on the serial port too.
pub fn entry(iso_entry: &str) -> Option<String> {
    let options = iso_entry.lines().find_map(|line| line.trim().strip_prefix("options"))?.trim();
    options.contains("archisosearchuuid=").then(|| {
        format!(
            "title Install Arch Linux for Guesthouse\nlinux /arch/vmlinuz-linux\ninitrd /arch/initramfs-linux.img\n\
             options {options} console=tty0 console=ttyS0,115200\n"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_keeps_the_isos_own_search() {
        let iso = "title    Arch Linux install medium (x86_64, UEFI)\nsort-key 01\nlinux    /arch/boot/x86_64/vmlinuz-linux\n\
                   initrd   /arch/boot/x86_64/initramfs-linux.img\noptions  archisobasedir=arch archisosearchuuid=2026-12-01-16-10-24-00 \n";
        let made = entry(iso).unwrap();
        assert!(
            made.contains(
                "options archisobasedir=arch archisosearchuuid=2026-12-01-16-10-24-00 console=tty0"
            )
        );
        assert!(made.contains("linux /arch/vmlinuz-linux\n"));
        assert_eq!(entry("options quiet\n"), None);
    }

    #[test]
    fn the_answer_runs_the_install() {
        assert!(
            USER_DATA.contains("guesthouse/arch-install.sh")
                && USER_DATA.contains("guesthouse-install-finished")
        );
        assert!(INSTALL.1.contains("install.sh"));
        // It writes to the port that the live system has a login prompt on.
        let gone = USER_DATA.find("systemctl mask --runtime --now serial-getty@ttyS0.service").unwrap();
        assert!(gone < USER_DATA.find("guesthouse/arch-install.sh /run").unwrap());
    }
}
