//! The files `prepare` puts on a new guest's disk: an answer file that takes Windows past its first
//! questions with a local account, the script Windows runs when it has set itself up, and the report
//! that script schedules.

/// Run as SYSTEM at every start, it writes what the guest sees of its GPU to a file and to COM1.
pub const REPORT: &str = include_str!("../guest/report.ps1");
/// The report's file, from the root of the guest's Windows volume, which `boot` reads once the
/// machine has stopped. `report.ps1` names it as `C:\Guesthouse\report.txt`.
pub const REPORT_FILE: &str = r"Guesthouse\report.txt";
/// The report's last line, on either system's serial port, and whether a line from the guest is it.
pub use guesthouse_serial_words_core::windows_host::{REPORT_DONE, report_done};

/// What `Guesthouse\share.txt` holds when a Windows guest has shares: a line for each, its name, the
/// port of the host's Plan 9 server it reaches it on, and `rw` or `ro`, as `shared 50001 rw`.
/// `report.ps1` reads them and starts `guesthouse-guest-share.exe` with each line's.
pub fn share_marker(shares: &[crate::settings::Share]) -> String {
    shares
        .iter()
        .map(|share| {
            format!(
                "{} {} {}\r\n",
                share.name(),
                guesthouse_hcs::schema::PLAN9_WINDOWS_PORT,
                if share.read_only { "ro" } else { "rw" }
            )
        })
        .collect()
}

/// What the host writes on a guest's serial port to ask it to shut down. `report.ps1` listens for it
/// in Windows and `shutdown.sh` in Ubuntu.
pub use guesthouse_serial_words_core::windows_host::SHUTDOWN_LINE;

/// Where the report goes, from the root of the guest's Windows volume. `SetupComplete.cmd` names it
/// as `C:\Guesthouse\report.ps1`.
pub const REPORT_PATH: &str = r"Guesthouse\report.ps1";
/// Where the host says who may reach the ports a Windows guest lets in, Remote Desktop's and its
/// screen's, from the root of its Windows volume. `report.ps1` names it as `C:\Guesthouse\hosts.txt`.
/// Written before each start; with none, the guest lets nobody in by those rules.
pub const HOSTS_PATH: &str = r"Guesthouse\hosts.txt";
/// Present on a Windows guest's disk when this boot has no GPU assigned (the first setup boot or a
/// CPU-only machine), so `report.ps1` skips waiting for a non-Microsoft GPU driver.
pub const NO_GPU_PATH: &str = r"Guesthouse\no-gpu.txt";

/// What [`HOSTS_PATH`] holds: the network the machine is on, `shared` or `bridged`, then this PC's
/// addresses, a line each. On the shared network the guest also lets in its default gateway, which
/// is this PC on that network, where port forwards reach it from, and may not have an address yet
/// when the file is written, as Windows makes the network's adapter as the machine starts.
pub fn hosts_file(bridged: bool, addresses: &[std::net::Ipv4Addr]) -> String {
    let mut text = String::from(if bridged { "bridged\n" } else { "shared\n" });
    for address in addresses {
        text.push_str(&format!("{address}\n"));
    }
    text
}

pub const SETUP_COMPLETE: &str = include_str!("../guest/SetupComplete.cmd");
/// Windows runs this once its own setup is done.
pub const SETUP_COMPLETE_PATH: &str = r"Windows\Setup\Scripts\SetupComplete.cmd";
/// Windows reads the answer file here on the first start of an image applied with no Setup.
pub const ANSWER_FILE_PATH: &str = r"Windows\Panther\unattend.xml";

/// The Windows host's XML escape, which leaves the apostrophe as it is.
#[cfg(test)]
use guesthouse_answers_core::windows_host::escape;
/// An answer file for the oobeSystem pass, in the image's language: every first-start question skipped, and
/// one local administrator. The Windows host's, in the shared crate.
pub use guesthouse_answers_core::windows_host::{DEFAULT_LANGUAGE, answer_file};

#[cfg(test)]
#[path = "guest_golden.rs"]
mod answers_golden;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_file_makes_the_named_administrator() {
        let file = answer_file("guest", "p&ss<word>", DEFAULT_LANGUAGE);
        assert!(file.contains("<Name>guest</Name>"));
        assert!(file.contains("<Value>p&amp;ss&lt;word&gt;</Value>"));
        assert!(file.contains("<Group>Administrators</Group>"));
    }

    /// The account rules take capitals, dots and spaces between words in a Windows guest's name,
    /// which go into the file as they are.
    #[test]
    fn a_name_with_capitals_dots_and_spaces_is_written_as_it_is() {
        let file = answer_file("Ann B.Lee", "p", DEFAULT_LANGUAGE);
        assert!(file.contains("<Name>Ann B.Lee</Name>"));
    }

    #[test]
    fn both_reports_end_with_the_line_boot_waits_for() {
        let done = REPORT_DONE.trim_start_matches("guesthouse: ");
        assert!(REPORT.contains(&format!("Send-Line '{done}'")));
        let gpu = linux::FILES.iter().find(|(path, _)| path.ends_with("gpu.sh")).unwrap().1;
        assert!(gpu.contains(&format!("say \"{done}\"")));
        assert!(report_done("guesthouse: report done"));
        assert!(!report_done("say \"guesthouse: report done\""));
    }

    #[test]
    fn the_share_marker_is_a_line_a_share_the_report_reads_as_name_port_and_mode() {
        use crate::settings::Share;
        let share = |slot, read_only| Share { folder: "D:\\x".into(), read_only, slot };
        assert_eq!(share_marker(&[share(0, false)]), "shared 50001 rw\r\n");
        assert_eq!(
            share_marker(&[share(0, true), share(2, false)]),
            "shared 50001 ro\r\nshared3 50001 rw\r\n"
        );
        assert_eq!(share_marker(&[]), "");
        // The report splits each line on white space and takes those three, as the host wrote them,
        // and takes the slot from the name.
        assert!(REPORT.contains("-split '\\s+'"));
        assert!(REPORT.contains(r"C:\Guesthouse\share.txt"));
        assert!(REPORT.contains("-eq 'ro'"));
        assert!(REPORT.contains("'^shared(\\d*)$'"));
        // And what it runs and installs is where the host puts it.
        assert!(REPORT.contains(r"$shareFolder = 'C:\Guesthouse\share'"));
        assert!(REPORT.contains("'guesthouse-guest-share.exe'"));
        assert!(REPORT.contains("'winfsp.msi'"));
    }

    #[test]
    fn the_guest_is_told_its_network_and_this_pcs_addresses_a_line_each() {
        use std::net::Ipv4Addr;
        let addresses = [Ipv4Addr::new(192, 168, 1, 20), Ipv4Addr::new(172, 30, 0, 1)];
        assert_eq!(hosts_file(true, &addresses), "bridged\n192.168.1.20\n172.30.0.1\n");
        assert_eq!(hosts_file(false, &[]), "shared\n");
        assert!(REPORT.contains(&format!(r"'C:\{HOSTS_PATH}'")), "the guest reads the file by this name");
    }

    /// Remote Desktop is let in by the report's own rule, at every start, and SetupComplete.cmd turns
    /// on no firewall rule of Windows' own.
    #[test]
    fn remote_desktop_is_let_in_by_the_reports_rule_alone() {
        assert!(SETUP_COMPLETE.contains("fDenyTSConnections"));
        assert!(!SETUP_COMPLETE.to_lowercase().contains("advfirewall"), "{SETUP_COMPLETE}");
        assert!(REPORT.contains("'@FirewallAPI.dll,-28752'"));
        assert!(REPORT.contains("Get-DesktopAddresses $hostsFile $hostAddresses"));
        assert!(REPORT.contains("Set-RemoteDesktop $desktopAddresses 'Guesthouse Remote Desktop'"));
    }

    #[test]
    fn the_scripts_agree_on_where_the_report_is() {
        assert!(SETUP_COMPLETE.contains(&format!(r"C:\{REPORT_PATH}")));
        assert!(REPORT.contains("COM1"));
        assert!(REPORT.contains(&format!(r"C:\{REPORT_FILE}")));
    }
}

/// What a Linux guest's files disk holds for its install and its GPU.
pub mod linux {
    /// The files disk's FAT label, which is also how Ubuntu's installer finds its answer file there.
    pub const LABEL: &str = "CIDATA";
    /// What the guest says on its serial port when its install is done, as `user-data` writes it,
    /// and whether a line from the guest is it.
    pub use guesthouse_serial_words_core::windows_host::linux::{INSTALL_FINISHED, install_finished};
    /// The guest's GPU files on the files disk, which it mounts at /usr/lib/wsl.
    pub const WSL_LIB: &str = r"wsl\lib";
    pub const WSL_DRIVERS: &str = r"wsl\drivers";
    /// The file install.sh makes the guest's administrator from. The guest has the files disk
    /// read-only, so the host takes it off at the first start after the install.
    pub const ACCOUNT: &str = r"guesthouse\account";
    /// Who besides the loopback may sign in to the guest's sshd with a password, as
    /// [`super::hosts_file`] writes it:
    /// `gpu.sh` reads it at every start with `ssh-from.sh`.
    pub const HOSTS: &str = r"guesthouse\hosts.txt";
    /// The number of a machine that is a copy, by which `new-identity.sh` knows that it is one.
    pub const COPY: &str = r"guesthouse\copy";
    /// Ubuntu's installer's answer file, which the host takes off with the account, so the installed
    /// system never takes it for its own.
    pub const USER_DATA: &str = "user-data";

    const GRUB: &str = include_str!("../guest/linux/grub.cfg");

    /// Files written to the files disk, by their path on it. The boot menu is in each place
    /// Ubuntu's GRUB may look for it, by the folder it started from or by its own search.
    pub const FILES: [(&str, &str); 33] = [
        (r"EFI\BOOT\grub.cfg", GRUB),
        (r"EFI\ubuntu\grub.cfg", GRUB),
        (r"boot\grub\grub.cfg", GRUB),
        (r".disk\info", "Guesthouse's files disk\n"),
        (USER_DATA, include_str!("../guest/linux/user-data")),
        ("meta-data", include_str!("../guest/linux/meta-data")),
        (r"guesthouse\install.sh", include_str!("../guest/linux/install.sh")),
        (r"guesthouse\start.sh", include_str!("../guest/linux/start.sh")),
        (r"guesthouse\gpu.sh", include_str!("../guest/linux/gpu.sh")),
        (r"guesthouse\guesthouse-gpu.service", include_str!("../guest/linux/guesthouse-gpu.service")),
        (r"guesthouse\shutdown.sh", include_str!("../guest/linux/shutdown.sh")),
        (
            r"guesthouse\guesthouse-shutdown.service",
            include_str!("../guest/linux/guesthouse-shutdown.service"),
        ),
        (r"guesthouse\guesthouse-ssh.socket", include_str!("../guest/linux/guesthouse-ssh.socket")),
        (r"guesthouse\guesthouse-ssh.service", include_str!("../guest/linux/guesthouse-ssh.service")),
        (r"guesthouse\guesthouse-hv_sock.conf", include_str!("../guest/linux/guesthouse-hv_sock.conf")),
        (r"guesthouse\ssh-from.sh", include_str!("../guest/linux/ssh-from.sh")),
        (r"guesthouse\new-identity.sh", include_str!("../guest/linux/new-identity.sh")),
        // Copy and paste with the viewer: the helper that every Linux guest of a Linux host has, with a unit
        // and a rule of its own here.
        (r"guesthouse\clipboard.py", include_str!("../../../guest/linux/setup/guest/clipboard.py")),
        (
            r"guesthouse\guesthouse-clipboard.service",
            include_str!("../guest/linux/guesthouse-clipboard.service"),
        ),
        (
            r"guesthouse\70-guesthouse-clipboard.rules",
            include_str!("../guest/linux/70-guesthouse-clipboard.rules"),
        ),
        (r"guesthouse\dxgkrnl\build.sh", include_str!("../guest/linux/dxgkrnl/build.sh")),
        (r"guesthouse\dxgkrnl\Kbuild", include_str!("../guest/linux/dxgkrnl/Kbuild")),
        (
            r"guesthouse\dxgkrnl\guesthouse-compat.h",
            include_str!("../guest/linux/dxgkrnl/guesthouse-compat.h"),
        ),
        // A machine made with a desktop: its setup in the installer, the presenter's unit, and
        // ghkms, built at each new kernel's first start.
        (r"guesthouse\desktop.sh", include_str!("../guest/linux/desktop.sh")),
        (
            r"guesthouse\guesthouse-presenter.service",
            include_str!("../guest/linux/guesthouse-presenter.service"),
        ),
        (r"guesthouse\ghkms\build.sh", include_str!("../guest/linux/ghkms/build.sh")),
        (r"guesthouse\ghkms\Kbuild", include_str!("../guest/linux/ghkms/Kbuild")),
        (r"guesthouse\ghkms\ghkms.h", include_str!("../guest/linux/ghkms/ghkms.h")),
        (r"guesthouse\ghkms\ghkms_uapi.h", include_str!("../guest/linux/ghkms/ghkms_uapi.h")),
        (r"guesthouse\ghkms\ghkms_drv.c", include_str!("../guest/linux/ghkms/ghkms_drv.c")),
        (r"guesthouse\ghkms\ghkms_gem.c", include_str!("../guest/linux/ghkms/ghkms_gem.c")),
        (r"guesthouse\ghkms\ghkms_kms.c", include_str!("../guest/linux/ghkms/ghkms_kms.c")),
        (r"guesthouse\ghkms\ghkms_present.c", include_str!("../guest/linux/ghkms/ghkms_present.c")),
    ];

    /// The installer's own boot files, from its ISO to the files disk. Shim starts first, as the
    /// firmware's fallback, and starts GRUB beside it, which finds the menu above.
    pub const BOOT_FILES: [(&str, &str); 3] = [
        (r"EFI\boot\bootx64.efi", r"EFI\BOOT\BOOTX64.EFI"),
        (r"EFI\boot\grubx64.efi", r"EFI\BOOT\grubx64.efi"),
        (r"EFI\boot\mmx64.efi", r"EFI\BOOT\mmx64.efi"),
    ];

    /// What marks an ISO as Ubuntu's installer: the kernel and initrd the boot menu starts.
    pub const INSTALLER_KERNEL: &str = r"casper\vmlinuz";
    pub const INSTALLER_INITRD: &str = r"casper\initrd";

    /// The line `install.sh` reads, `user password`, as the shared crate makes it.
    pub use guesthouse_answers_core::windows_host::ubuntu::account;

    /// A file as Linux needs it. A Windows checkout may have turned its line endings into CRLF,
    /// and `#!/bin/sh` with a carriage return after it runs nothing.
    pub fn unix_text(text: &str) -> String {
        text.replace("\r\n", "\n")
    }

    /// Which Linux an installer ISO is, by the kernel its boot menu starts. Each installs with no
    /// questions from the files disk and then runs the same scripts (`install.sh`, `gpu.sh`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Distro {
        Ubuntu,
        Fedora,
        Debian,
        Arch,
    }

    impl Distro {
        pub const ALL: [Distro; 4] = [Distro::Ubuntu, Distro::Fedora, Distro::Debian, Distro::Arch];

        #[allow(clippy::disallowed_methods)] // the host's own ISO, not a guest's disk
        pub fn of(iso_root: &std::path::Path) -> Option<Distro> {
            Self::ALL.into_iter().find(|distro| iso_root.join(distro.kernel()).is_file())
        }

        /// The installer's kernel on its ISO.
        pub fn kernel(self) -> &'static str {
            match self {
                Distro::Ubuntu => INSTALLER_KERNEL,
                Distro::Fedora => super::fedora::INSTALLER_KERNEL,
                Distro::Debian => super::debian::INSTALLER_KERNEL,
                Distro::Arch => super::arch::INSTALLER_KERNEL,
            }
        }

        pub fn name(self) -> &'static str {
            match self {
                Distro::Ubuntu => "Ubuntu",
                Distro::Fedora => "Fedora",
                Distro::Debian => "Debian",
                Distro::Arch => "Arch Linux",
            }
        }

        /// Its `ID` in os-release, which also names its desktop files' folder.
        pub fn word(self) -> &'static str {
            match self {
                Distro::Ubuntu => "ubuntu",
                Distro::Fedora => "fedora",
                Distro::Debian => "debian",
                Distro::Arch => "arch",
            }
        }

        pub fn initrd(self) -> &'static str {
            match self {
                Distro::Ubuntu => INSTALLER_INITRD,
                Distro::Fedora => super::fedora::INSTALLER_INITRD,
                Distro::Debian => super::debian::INSTALLER_INITRD,
                Distro::Arch => super::arch::INSTALLER_INITRD,
            }
        }
    }
}

pub mod arch;
pub mod debian;

/// What a Fedora guest's files disk holds besides the scripts it shares with Ubuntu: a boot menu
/// for Fedora's installer and its kickstart, Fedora's answer file.
pub mod fedora {
    pub const INSTALLER_KERNEL: &str = r"images\pxeboot\vmlinuz";
    pub const INSTALLER_INITRD: &str = r"images\pxeboot\initrd.img";
    /// The kickstart, which the boot menu names, and the host takes off with the account.
    pub const KICKSTART: &str = "ks.cfg";
    pub const KICKSTART_TEXT: &str = include_str!("../guest/fedora/ks.cfg");
    /// Where Fedora's GRUB, started from the files disk, looks for its menu.
    pub const MENUS: [&str; 2] = [r"EFI\BOOT\grub.cfg", r"EFI\fedora\grub.cfg"];
    /// The ISO's own menu, which names where the installer's second stage is.
    pub const ISO_MENU: &str = r"EFI\BOOT\grub.cfg";
    const MENU: &str = include_str!("../guest/fedora/grub.cfg");

    /// The boot menu, starting the installer's second stage from `stage2` (`inst.stage2=...`).
    pub fn menu(stage2: &str) -> String {
        super::linux::unix_text(MENU).replace("@STAGE2@", stage2)
    }

    /// The `inst.stage2=...` the ISO's own menu starts its installer with.
    pub fn stage2(iso_menu: &str) -> Option<String> {
        iso_menu.split_whitespace().find(|word| word.starts_with("inst.stage2=")).map(str::to_owned)
    }

    /// The release from `inst.stage2=hd:LABEL=Fedora-S-dvd-x86_64-45`: "45".
    pub fn release(stage2: &str) -> Option<String> {
        let last = stage2.rsplit('-').next()?;
        (!last.is_empty() && last.chars().all(|c| c.is_ascii_digit())).then(|| last.to_owned())
    }
}

#[cfg(test)]
mod fedora_tests {
    use super::fedora::*;

    #[test]
    fn the_menu_starts_the_isos_second_stage_with_the_kickstart() {
        let iso = "menuentry 'Install Fedora 45' {\nlinux /images/pxeboot/vmlinuz inst.stage2=hd:LABEL=Fedora-S-dvd-x86_64-45 quiet\n";
        let stage2 = stage2(iso).unwrap();
        assert_eq!(stage2, "inst.stage2=hd:LABEL=Fedora-S-dvd-x86_64-45");
        assert_eq!(release(&stage2).as_deref(), Some("45"));
        let menu = menu(&stage2);
        assert!(
            menu.contains(
                "vmlinuz inst.stage2=hd:LABEL=Fedora-S-dvd-x86_64-45 inst.ks=hd:LABEL=CIDATA:/ks.cfg"
            )
        );
        assert!(!menu.contains("@STAGE2@") && !menu.contains('\r'));
        assert_eq!(stage2_or_none("no stage here"), None);
    }

    fn stage2_or_none(text: &str) -> Option<String> {
        stage2(text)
    }

    #[test]
    fn the_kickstart_runs_install_sh_and_says_when_it_has_finished() {
        let words = super::linux::INSTALL_FINISHED;
        assert!(KICKSTART_TEXT.contains(&format!("echo {words} > /dev/ttyS0")));
        assert!(KICKSTART_TEXT.contains("guesthouse/install.sh /run/guesthouse-files /mnt/sysroot"));
        assert!(KICKSTART_TEXT.contains("LABEL=CIDATA"));
    }
}

#[cfg(test)]
mod linux_tests {
    use super::SHUTDOWN_LINE;
    use super::linux::*;

    #[test]
    fn every_files_disk_path_is_a_plain_path_to_a_file_from_this_tree() {
        // A path with a control character in it (seen: a backspace for "\b") can't be written, and
        // then every start of every Linux guest fails at its files disk.
        for (path, _) in FILES.iter().chain(BOOT_FILES.iter()) {
            assert!(path.chars().all(|c| !c.is_control()), "{path:?}");
            assert!(!path.contains('/'), "{path:?} uses Windows' separator");
        }
        for name in ["ghkms\\build.sh", "ghkms\\Kbuild", "desktop.sh", "guesthouse-presenter.service"] {
            assert!(FILES.iter().any(|(path, _)| path.ends_with(name)), "{name}");
        }
    }

    #[test]
    fn the_answer_file_says_what_boot_waits_for() {
        let user_data = FILES.iter().find(|(path, _)| *path == "user-data").unwrap().1;
        assert!(user_data.contains(&format!("echo {INSTALL_FINISHED} > /dev/ttyS0")));
        assert!(user_data.contains(&format!("LABEL={LABEL}")));
    }

    #[test]
    fn the_boot_menu_starts_the_installer_unattended_on_the_serial_port_too() {
        let grub = FILES[0].1;
        assert!(grub.contains("autoinstall ds=nocloud"));
        assert!(grub.contains("console=ttyS0"));
        assert!(grub.contains(&format!("/{}", INSTALLER_KERNEL.replace('\\', "/"))));
        assert!(grub.contains(&format!("/{}", INSTALLER_INITRD.replace('\\', "/"))));
    }

    #[test]
    fn the_install_script_reads_the_account_where_it_is_written() {
        let install = FILES.iter().find(|(path, _)| path.ends_with("install.sh")).unwrap().1;
        assert!(install.contains(&format!("$files/{}", ACCOUNT.replace('\\', "/"))));
    }

    fn file(name: &str) -> &'static str {
        FILES.iter().find(|(path, _)| path.ends_with(name)).unwrap().1
    }

    /// What ssh-from.sh prints for this hosts file and these gateways, run by `sh` as gpu.sh runs
    /// it. None where there is no `sh`.
    #[cfg(unix)]
    fn ssh_from(hosts: Option<&str>, gateways: &[&str]) -> Option<String> {
        ssh_from_on(hosts, gateways, &[])
    }

    /// The same, with the guest's own networks as gpu.sh reads them.
    #[cfg(unix)]
    fn ssh_from_on(hosts: Option<&str>, gateways: &[&str], networks: &[&str]) -> Option<String> {
        let folder =
            std::env::temp_dir().join(format!("gh-ssh-from-{}-{}", std::process::id(), next_number()));
        std::fs::create_dir_all(&folder).unwrap();
        let script = folder.join("ssh-from.sh");
        std::fs::write(&script, unix_text(file("ssh-from.sh"))).unwrap();
        let hosts_file = folder.join("hosts.txt");
        if let Some(text) = hosts {
            std::fs::write(&hosts_file, text).unwrap();
        }
        let ran = crate::output_of(
            std::process::Command::new("sh")
                .arg(&script)
                .arg(&hosts_file)
                .arg(gateways.join(" "))
                .arg(networks.join(" ")),
        );
        let _ = std::fs::remove_dir_all(&folder);
        let ran = ran.ok()?;
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        Some(String::from_utf8(ran.stdout).unwrap())
    }

    #[cfg(unix)]
    fn next_number() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    /// The addresses ssh-from.sh takes a password from: every other one takes keys only.
    #[cfg(unix)]
    fn only_from(said: &str) -> Vec<String> {
        let line = said.lines().find_map(|line| line.strip_prefix("Match Address *,!")).unwrap_or_default();
        assert!(
            said.contains("\n    PasswordAuthentication no\n    KbdInteractiveAuthentication no\n"),
            "{said}"
        );
        line.split(",!").map(str::to_owned).collect()
    }

    /// An Ubuntu guest's sshd takes a password from the loopback, where the host's relay over a
    /// Hyper-V socket arrives, and from this PC: its addresses, and on the shared network the guest's
    /// gateway, which is where a port forward and this PC's own SSH to the guest's address come from.
    /// A bridged guest's gateway is its router, which isn't this PC.
    #[cfg(unix)]
    #[test]
    fn ssh_takes_a_password_only_from_the_loopback_and_this_pc_on_the_shared_network() {
        let Some(said) = ssh_from(Some("shared\r\n192.168.1.20\r\nnot one; rm -rf /\r\n"), &["172.29.1.1"])
        else {
            return;
        };
        assert_eq!(only_from(&said), ["127.0.0.1", "::1", "192.168.1.20", "172.29.1.1"]);
        let bridged = ssh_from(Some("bridged\n192.168.1.20\n100.64.1.2\n"), &["192.168.1.1"]).unwrap();
        assert_eq!(only_from(&bridged), ["127.0.0.1", "::1", "192.168.1.20", "100.64.1.2"]);
    }

    /// A bridged guest also takes a password from its own networks, as other devices reach it there
    /// directly; on the shared network its network is never let in, and a network that isn't one is
    /// left out.
    #[cfg(unix)]
    #[test]
    fn a_bridged_guest_takes_a_password_from_its_own_network_too() {
        let networks = ["192.168.1.0/24", "10.1.0.0/16", "bad/24", "192.168.2.0/99", "192.168.3.0"];
        let Some(bridged) = ssh_from_on(Some("bridged\n192.168.1.20\n"), &["192.168.1.1"], &networks) else {
            return;
        };
        assert_eq!(
            only_from(&bridged),
            ["127.0.0.1", "::1", "192.168.1.20", "192.168.1.0/24", "10.1.0.0/16"]
        );
        let nothing_known = ssh_from_on(Some("bridged\n"), &[], &["192.168.1.0/24"]).unwrap();
        assert_eq!(only_from(&nothing_known), ["127.0.0.1", "::1", "192.168.1.0/24"]);
        let shared =
            ssh_from_on(Some("shared\n192.168.1.20\n"), &["172.29.1.1"], &["172.29.0.0/20"]).unwrap();
        assert_eq!(only_from(&shared), ["127.0.0.1", "::1", "192.168.1.20", "172.29.1.1"]);
    }

    /// With no address of this PC's known, only the loopback takes a password, so the relay still
    /// works.
    #[cfg(unix)]
    #[test]
    fn with_no_address_known_ssh_takes_a_password_from_the_loopback_alone() {
        for hosts in [None, Some(""), Some("bridged\n"), Some("tunnel\n192.168.1.20\n")] {
            let Some(said) = ssh_from(hosts, &["192.168.1.1"]) else { return };
            assert_eq!(only_from(&said), ["127.0.0.1", "::1"], "{hosts:?}");
        }
    }

    /// sshd itself, where this PC has one, reads the settings as meant: the loopback and this PC may
    /// use a password, any other address keys only, even with a file read after it that turns
    /// passwords on, as Ubuntu's `50-cloud-init.conf` does.
    #[cfg(unix)]
    #[test]
    fn sshd_takes_passwords_from_this_pc_alone_and_keys_from_anywhere() {
        let sshd = std::path::Path::new("/usr/sbin/sshd");
        let Some(said) = ssh_from(Some("shared\n192.168.1.20\n"), &["172.29.1.1"]).filter(|_| sshd.is_file())
        else {
            return;
        };
        let folder = std::env::temp_dir().join(format!("gh-sshd-{}-{}", std::process::id(), next_number()));
        std::fs::create_dir_all(&folder).unwrap();
        let key = folder.join("key");
        let made = crate::output_of(
            std::process::Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(&key),
        );
        if !made.is_ok_and(|made| made.status.success()) {
            let _ = std::fs::remove_dir_all(&folder);
            return;
        }
        let drop_ins = folder.join("sshd_config.d");
        std::fs::create_dir_all(&drop_ins).unwrap();
        std::fs::write(drop_ins.join("10-guesthouse-from.conf"), &said).unwrap();
        std::fs::write(drop_ins.join("50-cloud-init.conf"), "PasswordAuthentication yes\n").unwrap();
        let config = folder.join("sshd_config");
        std::fs::write(
            &config,
            format!(
                "Include {}/*.conf\nHostKey {}\nKbdInteractiveAuthentication yes\nUsePAM no\n",
                drop_ins.display(),
                key.display()
            ),
        )
        .unwrap();
        let settings = |address: &str| {
            let ran = crate::output_of(
                std::process::Command::new(sshd)
                    .arg("-T")
                    .arg("-f")
                    .arg(&config)
                    .arg("-C")
                    .arg(format!("user=guesthouse,host=pc,addr={address}")),
            )
            .unwrap();
            assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
            let said = String::from_utf8_lossy(&ran.stdout).to_lowercase();
            ["passwordauthentication", "kbdinteractiveauthentication", "pubkeyauthentication"]
                .map(|name| said.lines().any(|line| line == format!("{name} yes")))
        };
        let answers: Vec<[bool; 3]> =
            ["127.0.0.1", "::1", "192.168.1.20", "172.29.1.1", "192.168.1.77", "fe80::5"]
                .into_iter()
                .map(settings)
                .collect();
        let _ = std::fs::remove_dir_all(&folder);
        let password = [true, true, true];
        let keys_only = [false, false, true];
        assert_eq!(answers, [password, password, password, password, keys_only, keys_only]);
    }

    #[test]
    fn gpu_sh_keeps_who_may_use_a_password_from_the_hosts_file() {
        let gpu = file("gpu.sh");
        assert!(gpu.contains(&format!("\"$files/{}\"", HOSTS.replace('\\', "/"))), "{gpu}");
        assert!(gpu.contains("sh \"$here/ssh-from.sh\""));
        assert!(gpu.contains("ssh_from=/etc/ssh/sshd_config.d/10-guesthouse-from.conf"));
        assert!(gpu.contains("if said=$(sshd -t 2>&1); then"), "settings sshd won't read are never kept");
    }

    /// How both scripts ask for Hyper-V. Guesthouse's own VMM can have its bus too, and says its name.
    const ASKS_FOR_HYPER_V: &str = "if [ -d /sys/bus/vmbus ] && ! grep -qsx Guesthouse /sys/class/dmi/id/sys_vendor; \
         then on_hyper_v=yes; else on_hyper_v=no; fi\n";

    /// SSH without a network and the shared folders are on Hyper-V's sockets, on Guesthouse's own VMM too. Virtio's
    /// module, which may have them there, goes first, and stays on Hyper-V.
    #[test]
    fn gpu_sh_has_the_sockets_wherever_hyper_vs_bus_is() {
        let gpu = file("gpu.sh");
        let place = |text: &str| gpu.find(text).unwrap_or_else(|| panic!("gpu.sh has no {text}"));
        let sockets = place("\nif [ -d /sys/bus/vmbus ] && [ ! -d /sys/module/hv_sock ]; then\n");
        let theirs = "    if [ \"$on_hyper_v\" = no ] && [ -d /sys/module/vmw_vsock_virtio_transport ]; then\n        \
                      modprobe -r vmw_vsock_virtio_transport 2>&1 | say_each sockets\n    fi\n    modprobe hv_sock ";
        assert!(sockets < place(theirs));
        let ssh = place("\nif [ -d /sys/bus/vmbus ] && [ -f \"$units/guesthouse-ssh.socket\" ]; then\n");
        assert!(place(theirs) < ssh && ssh < place("\nif [ -f \"$files/guesthouse/share\" ]; then\n"));
        assert_eq!(gpu.matches("modprobe hv_sock").count(), 1);
        // With its network off a guest never gets an address, and SSH is then the only way in. What needs a network
        // still comes after the wait.
        let wait =
            place("\nwhile [ \"$waited\" -lt 60 ] && [ -z \"$(ip -4 -o address show scope global)\" ]; do\n");
        assert!(place("systemctl start guesthouse-ssh.socket") < wait && wait < place("\nssh_from="));
    }

    /// Guesthouse's own VMM has no GPU-PV: dxgkrnl would never load there, and each start would build it.
    #[test]
    fn gpu_sh_takes_what_is_hyper_vs_only_on_hyper_v() {
        let gpu = file("gpu.sh");
        let place = |text: &str| gpu.find(text).unwrap_or_else(|| panic!("gpu.sh has no {text}"));
        let asked = place(ASKS_FOR_HYPER_V);
        assert!(
            asked
                < place("if [ \"$on_hyper_v\" = yes ]; then driver=hv_netvsc; else driver=virtio_net; fi\n")
        );
        assert!(gpu.contains("driver: %s\\n      dhcp4: true\\n' \"$driver\" > \"$netplan\"\n"));
        assert!(gpu.contains("if [ \"$on_hyper_v\" = yes ] && [ -f /etc/guesthouse/desktop ] && ! modprobe"));
        assert!(gpu.contains("if [ \"$on_hyper_v\" = yes ] && [ -x /usr/lib/wsl/lib/nvidia-smi ]; then\n"));
        // systemd would say that hv_sock failed if virtio's module came first, so it is not asked for it there.
        let list = "/etc/modules-load.d/guesthouse-hv_sock.conf";
        let taken_away = gpu.split_once("if [ \"$on_hyper_v\" = no ]; then\n").unwrap().1;
        let taken_away = taken_away.split_once("\nelif [ -f ").unwrap().0;
        assert!(taken_away.ends_with(&format!("rm -f {list}")), "{taken_away}");
        let install = file("install.sh");
        let guarded = "if ! grep -qsx Guesthouse /sys/class/dmi/id/sys_vendor; then\n    cp ";
        assert!(
            install
                .split_once(guarded)
                .unwrap()
                .1
                .starts_with("\"$files/guesthouse/guesthouse-hv_sock.conf\"")
        );
        assert_eq!(install.matches("guesthouse-hv_sock.conf\" \"$target").count(), 1);
        let elsewhere = place("\nif [ \"$on_hyper_v\" = no ]; then\n    say ");
        assert!(elsewhere < place("\nelif ! modprobe dxgkrnl"));
        assert!(!gpu[..elsewhere].contains("modprobe dxgkrnl"));
    }

    /// There the desktop is on the kernel's simple display, and what is ghkms's would keep it from that.
    #[test]
    fn desktop_sh_puts_ghkms_and_its_mesa_in_only_on_hyper_v() {
        let desktop = file("desktop.sh");
        assert!(desktop.contains(ASKS_FOR_HYPER_V));
        let (mut on_hyper_v, mut elsewhere, mut there) = (String::new(), String::new(), false);
        for line in desktop.lines().filter(|line| !line.trim_start().starts_with('#')) {
            match line {
                "if [ \"$on_hyper_v\" = yes ]; then" => there = true,
                "fi" => there = false,
                _ if line.starts_with("elif ") => there = false,
                _ => {}
            }
            let part = if there { &mut on_hyper_v } else { &mut elsewhere };
            part.push_str(line);
            part.push('\n');
        }
        for what in [
            "no desktop files at",
            "etc/ld.so.conf.d/",
            "vulkan/icd.d",
            "modules-load.d/ghkms.conf",
            "mutter-device-ignore",
            "KWIN_DRM_DEVICES",
            "WLR_DRM_DEVICES",
            "enable guesthouse-presenter.service",
        ] {
            assert!(on_hyper_v.contains(what) && !elsewhere.contains(what), "{what}");
        }
        // Debian's kernel has no display there that a Wayland session could draw on.
        let on_debian = "if [ \"$on_hyper_v\" = no ] && [ \"$distro\" = debian ]; then\n";
        let (before, on_debian) = desktop.split_once(on_debian).unwrap();
        let on_debian = on_debian.split_once("\nfi\n").unwrap().0;
        assert!(on_debian.contains("    plasma)\n") && on_debian.contains("session=plasmax11\n"));
        let refused = on_debian.split_once("    sway | hyprland)\n").unwrap().1;
        assert!(refused.contains("choose GNOME, Plasma or another distribution\"\n        exit 1\n"));
        assert!(!before.contains("apt-get install"), "it says so before it fetches anything");
        for what in ["enable --force gdm.service", "AutomaticLogin=$user", "WLR_RENDERER=pixman"] {
            assert!(elsewhere.contains(what) && !on_hyper_v.contains(what), "{what}");
        }
    }

    #[test]
    fn gpu_sh_gives_a_copys_guest_its_own_identity_before_the_network_and_anything_slow() {
        let gpu = file("gpu.sh");
        let at = |text: &str| gpu.find(text).unwrap_or_else(|| panic!("{text}"));
        let number = format!("\"$files/{}\"", COPY.replace('\\', "/"));
        let given = at(&format!("sh \"$here/new-identity.sh\" {number}"));
        assert!(at("LABEL=CIDATA") < given);
        for later in ["netplan apply", "ip -4 -o address show", "dxgkrnl/build.sh"] {
            assert!(given < at(later), "{later}");
        }
    }

    /// The script itself, on a folder in place of the guest's root. None where there's no `sh` or `ssh-keygen`.
    #[cfg(unix)]
    #[test]
    fn a_copys_guest_makes_itself_keys_and_a_machine_id_once() {
        let base = std::env::temp_dir().join(format!("gh-copy-{}-{}", std::process::id(), next_number()));
        let ssh = base.join("root/etc/ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::create_dir_all(base.join("root/var/lib/dhcpcd")).unwrap();
        let write = |name: &str, text: &str| std::fs::write(base.join(name), text).unwrap();
        let read = |name: &str| std::fs::read_to_string(base.join(name)).unwrap_or_default();
        write("root/var/lib/dhcpcd/duid", "the original's\n");
        write("new-identity.sh", &unix_text(file("new-identity.sh")));
        write("uuid", "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0\n");
        write("root/etc/machine-id", "the original's\n");
        write("root/etc/ssh/ssh_host_ed25519_key", "the original's");
        write("root/etc/ssh/ssh_host_dsa_key", "of a kind that isn't made any more");
        let run = |number: &str| {
            write("number", number);
            let mut sh = std::process::Command::new("sh");
            sh.arg(base.join("new-identity.sh")).arg(base.join("number"));
            sh.env("GUESTHOUSE_GUEST_ROOT", base.join("root"))
                .env("GUESTHOUSE_UUID_SOURCE", base.join("uuid"));
            crate::output_of(&mut sh).unwrap()
        };
        let has_keygen = crate::output_of(std::process::Command::new("ssh-keygen").arg("-?")).is_ok();
        if has_keygen {
            assert!(run("not a number\n").stdout.is_empty());
            assert_eq!(read("root/etc/machine-id"), "the original's\n");

            let first = run("00000000000000000000000000000009\r\n");
            assert_eq!(first.stdout, b"renewed\n", "{}", String::from_utf8_lossy(&first.stderr));
            assert_eq!(read("root/etc/machine-id"), "0f1e2d3c4b5a69788796a5b4c3d2e1f0\n");
            let key = read("root/etc/ssh/ssh_host_ed25519_key");
            assert!(key.contains("PRIVATE KEY"), "{key}");
            assert!(!ssh.join("ssh_host_dsa_key").exists());
            assert!(!base.join("root/var/lib/dhcpcd/duid").exists());

            assert!(run("00000000000000000000000000000009\n").stdout.is_empty(), "once");
            assert_eq!(read("root/etc/ssh/ssh_host_ed25519_key"), key);
            assert_eq!(run("0000000000000000000000000000000a\n").stdout, b"renewed\n", "a copy of the copy");
            assert_ne!(read("root/etc/ssh/ssh_host_ed25519_key"), key);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_ssh_socket_listens_on_vsock_port_22_and_its_service_proxies_to_sshd() {
        let socket = file("guesthouse-ssh.socket");
        assert!(socket.contains("ListenStream=vsock::22\n"));
        assert!(socket.contains("Accept=no"));
        assert!(socket.contains("WantedBy=sockets.target"));
        let service = file("guesthouse-ssh.service");
        assert!(service.contains("ExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:22\n"));
        assert!(service.contains("Requires=guesthouse-ssh.socket"));
        assert_eq!(file("guesthouse-hv_sock.conf").lines().filter(|line| *line == "hv_sock").count(), 1);
    }

    #[test]
    fn the_ssh_port_is_the_one_the_host_dials() {
        // Port 22 as a Hyper-V service ID, which the host's relay connects to.
        let id = guesthouse_hcs::hvsock::guid_text(guesthouse_hcs::hvsock::vsock_service_id(22));
        assert_eq!(id, "{00000016-facb-11e6-bd58-64006a7986d3}");
        assert_eq!(crate::ssh::GUEST_PORT, 22);
    }

    #[test]
    fn a_new_guest_and_an_older_one_both_get_the_ssh_units() {
        let install = file("install.sh");
        let gpu = file("gpu.sh");
        for unit in ["guesthouse-ssh.socket", "guesthouse-ssh.service", "guesthouse-hv_sock.conf"] {
            assert!(install.contains(unit), "install.sh and {unit}");
            assert!(gpu.contains(unit), "gpu.sh and {unit}");
        }
        assert!(install.contains("systemctl enable guesthouse-ssh.socket"));
        assert!(gpu.contains("systemctl enable guesthouse-ssh.socket"));
    }

    #[test]
    fn only_a_line_of_its_own_says_the_install_is_done() {
        assert!(install_finished("guesthouse-install-finished"));
        assert!(!install_finished("running 'echo guesthouse-install-finished > /dev/ttyS0'"));
    }

    #[test]
    fn both_guests_wait_for_the_line_the_host_writes() {
        let ubuntu = FILES.iter().find(|(path, _)| path.ends_with("shutdown.sh")).unwrap().1;
        assert!(ubuntu.contains(&format!("ask=\"{SHUTDOWN_LINE}\"")));
        assert!(ubuntu.contains("/dev/ttyS0"));
        assert!(ubuntu.contains("systemctl poweroff"));
        assert!(crate::guest::REPORT.contains(&format!("-eq '{SHUTDOWN_LINE}'")));
    }

    #[test]
    fn the_shutdown_listener_is_a_service_the_guest_scripts_enable() {
        let find = |name: &str| FILES.iter().find(|(path, _)| path.ends_with(name)).unwrap().1;
        let service = find("guesthouse-shutdown.service");
        assert!(service.contains("ExecStart=/bin/sh /usr/lib/guesthouse/shutdown.sh"));
        assert!(service.contains("Restart=always"));
        for script in ["install.sh", "gpu.sh"] {
            assert!(
                find(script).contains("systemctl enable /usr/lib/guesthouse/guesthouse-shutdown.service")
            );
        }
    }

    #[test]
    fn line_endings_become_linuxs() {
        assert_eq!(unix_text("#!/bin/sh\r\necho hi\r\n"), "#!/bin/sh\necho hi\n");
    }
}
