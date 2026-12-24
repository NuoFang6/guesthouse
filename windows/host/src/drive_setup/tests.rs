use super::check::{EspTree, Fs, FsFacts, HEAD_BYTES, PartFacts, classify, file_system, guid_words};
use super::plan::{self, Change};
use guesthouse_control::Support;

const ROOT_UUID: &str = "6d1a2b3c-4d5e-4f60-8a7b-9c0d1e2f3a4b";

fn tree(files: &[(&str, Option<&str>)]) -> EspTree {
    let mut esp = EspTree::default();
    for (path, text) in files {
        esp.add(path, text.map(str::to_owned));
    }
    esp
}

fn esp_part() -> PartFacts {
    PartFacts {
        number: 1,
        kind: "EFI system".into(),
        part_uuid: "aaaaaaaa-0000-4000-8000-000000000001".into(),
        fs: Some(FsFacts { kind: Fs::Vfat, uuid: String::new() }),
    }
}

fn linux(number: u32, kind: &str, fs: Fs, uuid: &str) -> PartFacts {
    PartFacts {
        number,
        kind: kind.into(),
        part_uuid: format!("bbbbbbbb-0000-4000-8000-00000000000{number}"),
        fs: Some(FsFacts { kind: fs, uuid: uuid.into() }),
    }
}

/// The owner's Arch on Disk 1, as R1 read its EFI partition: systemd-boot, kernels on the ESP.
fn arch_esp(options: &str) -> EspTree {
    let entry = format!(
        "title   Arch Linux\nlinux   /vmlinuz-linux\ninitrd  /intel-ucode.img\ninitrd  /initramfs-linux.img\noptions {options}\n"
    );
    let fallback = "title Arch Linux (fallback)\nlinux /vmlinuz-linux\ninitrd /initramfs-linux-fallback.img\noptions rw\n";
    let mut esp = tree(&[
        ("EFI/BOOT/BOOTX64.EFI", None),
        ("EFI/systemd/systemd-bootx64.efi", None),
        ("loader/loader.conf", Some("default  arch.conf\ntimeout  3\nconsole-mode max\n")),
        ("loader/entries/arch-fallback.conf", Some(fallback)),
        ("vmlinuz-linux", None),
        ("intel-ucode.img", None),
        ("initramfs-linux.img", None),
        ("initramfs-linux-fallback.img", None),
    ]);
    esp.add("loader/entries/arch.conf", Some(entry));
    esp
}

#[test]
fn an_encrypted_root_is_not_supported_yet() {
    let esp = arch_esp("rd.luks.name=0f0f=root root=/dev/mapper/root rw");
    let parts = [esp_part(), linux(2, "Linux root", Fs::Luks, "0f0f")];
    let found = classify(Some(&esp), &parts);
    assert_eq!(found.check.support, Support::NotSupported);
    assert_eq!(
        found.check.line(),
        "Arch Linux, systemd-boot, LUKS: Guesthouse can't set it up. Its system is encrypted (LUKS), which Guesthouse can't set up yet."
    );
}

#[test]
fn without_an_esp_or_a_linux_file_system_nothing_can_be_set_up() {
    let parts = [linux(2, "Linux root", Fs::Ext("ext4"), ROOT_UUID)];
    let found = classify(None, &parts);
    assert_eq!(found.check.support, Support::NotSupported);
    assert!(found.check.reason.contains("No EFI partition"), "{}", found.check.reason);
    let found = classify(Some(&arch_esp("rw")), &[esp_part()]);
    assert_eq!(found.check.support, Support::NotSupported);
    assert!(found.check.reason.contains("No Linux file system"), "{}", found.check.reason);
}

#[test]
fn what_the_setup_doesnt_know_is_said_plainly() {
    let parts = [esp_part(), linux(2, "Linux root", Fs::Ext("ext4"), ROOT_UUID)];
    // Unified kernel images only.
    let uki = tree(&[("EFI/Linux/arch-linux.efi", None), ("EFI/systemd/systemd-bootx64.efi", None)]);
    let found = classify(Some(&uki), &parts);
    assert_eq!((found.check.support, found.check.loader.as_str()), (Support::Unknown, "systemd-boot"));
    // Arch with GRUB, whose settings are on the root (more in boot_tests).
    let grub = tree(&[("EFI/GRUB/grubx64.efi", None)]);
    let found = classify(Some(&grub), &parts);
    assert_eq!((found.check.support, found.check.loader.as_str()), (Support::NotSupported, "GRUB"));
    assert!(found.check.reason.contains("isn't supported for setup yet"), "{}", found.check.reason);
    // A distribution built on Arch, with kernel-install's layout.
    let mut endeavour = tree(&[
        ("loader/loader.conf", Some("default 4f2a*\n")),
        ("EFI/systemd/systemd-bootx64.efi", None),
        ("4f2a/6.18.1-arch1-1/linux", None),
        ("4f2a/6.18.1-arch1-1/initrd", None),
    ]);
    endeavour.add(
        "loader/entries/4f2a-6.18.1-arch1-1.conf",
        Some(format!("title EndeavourOS\nlinux /4f2a/6.18.1-arch1-1/linux\ninitrd /4f2a/6.18.1-arch1-1/initrd\noptions root=UUID={ROOT_UUID} rw\n")),
    );
    let found = classify(Some(&endeavour), &parts);
    assert_eq!(found.check.support, Support::Unknown);
    assert_eq!(found.check.system, "EndeavourOS");
    assert!(found.check.reason.contains("built on Arch Linux"), "{}", found.check.reason);
    // One it doesn't know at all.
    let gentoo = tree(&[(
        "loader/entries/gentoo.conf",
        Some("title Gentoo\nlinux /vmlinuz\noptions root=PARTUUID=bbbbbbbb-0000-4000-8000-000000000002\n"),
    )]);
    let found = classify(Some(&gentoo), &parts);
    assert_eq!((found.check.support, found.check.family.as_str()), (Support::Unknown, "other"));
    assert_eq!(found.check.file_system, "ext4", "the root found by its PARTUUID");
}

fn head() -> Vec<u8> {
    vec![0u8; HEAD_BYTES]
}

#[test]
fn file_systems_are_known_by_their_signatures() {
    let uuid: Vec<u8> = (0..16).collect();
    let words = "00010203-0405-0607-0809-0a0b0c0d0e0f";
    let mut ext = head();
    ext[1024 + 56..1024 + 58].copy_from_slice(&[0x53, 0xEF]);
    ext[1024 + 96] = 0x40; // extents
    ext[1024 + 104..1024 + 120].copy_from_slice(&uuid);
    assert_eq!(file_system(&ext), Some(FsFacts { kind: Fs::Ext("ext4"), uuid: words.into() }));
    let mut btrfs = head();
    btrfs[0x10040..0x10048].copy_from_slice(b"_BHRfS_M");
    btrfs[0x10020..0x10030].copy_from_slice(&uuid);
    assert_eq!(file_system(&btrfs), Some(FsFacts { kind: Fs::Btrfs, uuid: words.into() }));
    let mut xfs = head();
    xfs[..4].copy_from_slice(b"XFSB");
    xfs[32..48].copy_from_slice(&uuid);
    assert_eq!(file_system(&xfs), Some(FsFacts { kind: Fs::Xfs, uuid: words.into() }));
    let mut luks = head();
    luks[..6].copy_from_slice(b"LUKS\xba\xbe");
    luks[168..168 + 36].copy_from_slice(words.as_bytes());
    assert_eq!(file_system(&luks), Some(FsFacts { kind: Fs::Luks, uuid: words.into() }));
    assert_eq!(file_system(&head()), None);
    assert_eq!(file_system(&[0u8; 16]), None, "too short to say");
}

#[test]
fn a_gpt_guid_reads_as_partuuid_writes_it() {
    let stored =
        [0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
    assert_eq!(guid_words(&stored), "00112233-4455-6677-8899-aabbccddeeff");
}

#[test]
fn every_path_the_setup_writes_is_in_its_list() {
    let script = super::SCRIPTS.iter().find(|(name, _)| *name == "drive-setup.sh").unwrap().1;
    let mut checked = 0;
    for line in script.lines().map(str::trim) {
        let path = ["gh_file ", "gh_tree ", "put "].iter().find_map(|call| {
            let rest = line.strip_prefix(call)?;
            let word =
                rest.split_whitespace().find(|word| word.starts_with('/') || word.starts_with("\"/"))?;
            Some(word.trim_matches('"').split('$').next().unwrap_or_default().to_owned())
        });
        let Some(path) = path.filter(|path| path.len() > 1) else { continue };
        assert!(
            plan::LIST.contains(&path),
            "{path} is written by drive-setup.sh but not in drive-setup.list"
        );
        checked += 1;
    }
    assert!(checked >= 12, "only {checked} paths found");
    // And the three files kept in variables.
    for path in ["/usr/src/dxgkrnl-", "/usr/src/ghkms-", "/opt/ghkms-mesa", "/usr/lib/wsl"] {
        assert!(script.contains(path) && plan::LIST.contains(path), "{path}");
    }
}

#[test]
fn the_setup_fetches_the_dxgkrnl_commits_the_normal_guests_build() {
    let build = include_str!("../../guest/linux/dxgkrnl/build.sh");
    let script = super::SCRIPTS[0].1;
    let commits: Vec<&str> = build.lines().filter_map(|line| line.trim().strip_prefix("commit=")).collect();
    assert_eq!(commits.len(), 2);
    for commit in commits {
        assert!(script.contains(&format!("commit={commit}")), "{commit}");
    }
}

#[test]
fn the_changes_are_listed_for_each_family() {
    let arch = plan::system_changes("arch");
    assert!(arch.iter().any(|line| line.contains("/etc/mkinitcpio.conf.d/guesthouse.conf")));
    assert!(!arch.iter().any(|line| line.contains("dracut")));
    let ubuntu = plan::system_changes("ubuntu");
    assert!(ubuntu.iter().any(|line| line.contains("sources")));
    assert!(ubuntu.iter().all(|line| !line.contains("mkinitcpio.conf.d")));
}

#[test]
fn the_manifest_reads_back_and_its_undo_is_said_last_first() {
    let text = "# guesthouse drive manifest 1\nchange /etc/apt/sources.list.d/ubuntu.sources\ndir /usr/local/lib/guesthouse\nadd /usr/local/lib/guesthouse/guest-mode.sh\ntree /opt/ghkms-mesa\nunit guesthouse-guest-mode.service\ndkms dxgkrnl/1.4ee82e228f38\npackage dkms\nrebuild initramfs\n";
    let changes = plan::parse_manifest(text).unwrap();
    assert_eq!(changes[0], Change::Changed("/etc/apt/sources.list.d/ubuntu.sources".into()));
    assert_eq!(changes.len(), 8);
    assert_eq!(
        plan::removal_changes(&changes),
        [
            "Runs initramfs again",
            "Marks the package dkms as no longer needed",
            "Removes the DKMS module dxgkrnl/1.4ee82e228f38 from every kernel",
            "Disables guesthouse-guest-mode.service",
            "Removes /opt/ghkms-mesa",
            "Removes /usr/local/lib/guesthouse/guest-mode.sh",
            "Puts back /etc/apt/sources.list.d/ubuntu.sources as it was",
        ]
    );
    let marked = format!("{text}{}\n", plan::KNOWS_THE_OWN_VMM);
    assert_eq!(plan::parse_manifest(&marked).unwrap(), changes, "what isn't a change isn't undone");
    assert!(plan::parse_manifest("# guesthouse drive manifest 2\n").is_err(), "another version");
    assert!(plan::parse_manifest("# guesthouse drive manifest 1\nadd etc/x\n").is_err(), "not a whole path");
    assert!(plan::parse_manifest("# guesthouse drive manifest 1\nchmod /etc/x\n").is_err(), "unknown");
}

#[test]
fn the_setup_marks_its_list_once_guest_mode_is_in() {
    let script = |name| super::SCRIPTS.iter().find(|(found, _)| *found == name).unwrap().1.replace('\r', "");
    let line = format!("GH_KNOWS_OWN_VMM=\"{}\"\n", plan::KNOWS_THE_OWN_VMM);
    assert!(script("drive-manifest.sh").contains(&line));
    let setup = script("drive-setup.sh");
    let marks = setup.find("\ngh_line \"$GH_KNOWS_OWN_VMM\"\n").unwrap();
    assert!(setup.find("\nput \"$here/guest-mode.sh\"").unwrap() < marks);
    assert!(setup.find("\nput \"$here/guesthouse-drive-presenter.service\"").unwrap() < marks);
}

#[test]
#[allow(clippy::disallowed_methods)] // the test's own files
fn the_kept_list_says_whether_guest_mode_knows_the_own_vmm_and_goes_with_the_setup() {
    use super::files::{keep_manifest, kept_manifest, knows_hyper_v_alone};
    let folder = std::env::temp_dir().join(format!("guesthouse-kept-list-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let disk = folder.join("m.vhdx");
    assert!(!knows_hyper_v_alone(&disk), "it was never set up");

    let old = format!("{}\nadd /usr/local/lib/guesthouse/guest-mode.sh\n", plan::MANIFEST_HEADER);
    keep_manifest(&disk, Some(&old), true).unwrap();
    assert!(knows_hyper_v_alone(&disk));
    let new = format!("{old}{}\n", plan::KNOWS_THE_OWN_VMM);
    keep_manifest(&disk, Some(&new), true).unwrap();
    assert!(!knows_hyper_v_alone(&disk));
    std::fs::write(kept_manifest(&disk), [0xff, 0xfe]).unwrap();
    assert!(knows_hyper_v_alone(&disk), "nobody can tell");

    keep_manifest(&disk, None, false).unwrap();
    assert!(kept_manifest(&disk).is_file(), "a start that went wrong undid nothing");
    keep_manifest(&disk, None, true).unwrap();
    assert!(!kept_manifest(&disk).exists());
    std::fs::remove_dir(&folder).unwrap();
}
