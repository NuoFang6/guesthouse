//! A Linux guest: Ubuntu or Fedora, installed by its own installer on the machine's first boot, with
//! no questions and no screen (Ubuntu's autoinstall, Fedora's kickstart). Beside the guest's disk goes a small FAT disk, its files disk, which does
//! three jobs. Its UEFI fallback is the installer's own Shim and GRUB, which start the installer from
//! the ISO with a menu of ours. Its label, CIDATA, makes it the installer's answer file. And once the
//! guest runs, it holds the host's GPU files, which the guest mounts at /usr/lib/wsl as WSL has them:
//! the libraries from WSL and from the GPU's driver, and the driver's folder from the driver store.

use super::prepare::{BYTES_PER_GB, attach_new, diskpart, new_password, write, write_account};
use super::{linux_boot, volumes};
use crate::events::Sink;
use crate::guest::fedora;
use crate::guest::linux::{
    ACCOUNT, COPY, Distro, FILES, HOSTS, LABEL, USER_DATA, WSL_DRIVERS, WSL_LIB, account, unix_text,
};
use crate::machine::{Desktop, Guest};
use crate::record::{Record, files_disk};
use crate::settings::{PrepareSettings, Share};
use guesthouse_account_core::common::linux_name_problem;
use guesthouse_hcs::disk::{self, Kind, VirtualDisk};
use guesthouse_hcs::drivers::copy_folder;
use guesthouse_hcs::gpu::Card;
use guesthouse_hcs::guest_volume::{Entry, GuestVolume};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// What a firmware starts from a disk of which it knows nothing. On the files disk that is the installer.
const LOADER: &str = r"EFI\BOOT\BOOTX64.EFI";

/// The file on the files disk that names the shares for gpu.sh, a line each, as `NAME PORT ro` or
/// `NAME PORT rw`.
const SHARE: &str = r"guesthouse\share";

fn share_lines(shares: &[Share]) -> String {
    shares
        .iter()
        .map(|share| {
            let mode = if share.read_only { "ro" } else { "rw" };
            format!("{} {} {mode}\n", share.name(), guesthouse_hcs::schema::PLAN9_PORT)
        })
        .collect()
}

/// The folder on the files disk that holds the guest's own scripts.
const GUEST_SCRIPTS: &str = "guesthouse\\";
/// Room on the files disk beyond the GPU files, for a driver update that's larger.
const HEADROOM_BYTES: u64 = BYTES_PER_GB;
const SMALLEST_FILES_DISK_GB: u64 = 2;
/// Where the desktop files are beside the service, and which they are.
const DESKTOP_FILES: &str = r"guest\linux-desktop";
const DESKTOP_PAYLOAD: [&str; 2] = ["ghkms-mesa.tar.gz", "guesthouse-presenter"];
/// For a release with no build of Guesthouse's Mesa: the presenter, Mesa's patches and the script
/// that builds it, beside the service in this folder of the desktop files.
const DESKTOP_SOURCE: &str = "source";
const MESA_PATCHES: &str = "mesa-patches";
const MESA_BUILD: &str = "build.sh";
/// Where they go on the files disk, under the scripts' folder, until the install is done.
const DESKTOP_FOLDER: &str = "desktop-files";
/// The desktop chosen, for the installer's install.sh.
const DESKTOP_CHOICE: &str = r"guesthouse\desktop";
/// The file system the files disk is made with, which has no links.
const FILE_SYSTEM: &str = "FAT32";
/// diskpart formats FAT32 up to this size.
const LARGEST_FILES_DISK_GB: u64 = 32;
/// The library nvidia-smi and CUDA load beside NVIDIA's. It comes with WSL, not with the driver.
const DXCORE: &str = "libdxcore.so";

/// Makes a Linux guest's disks. It's given `card`, and without one its files disk has room for the driver of
/// `room_for`.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
pub fn prepare(
    settings: &PrepareSettings,
    disk_path: &Path,
    iso: &Path,
    iso_root: &Path,
    distro: Distro,
    (card, room_for): (Option<&Card>, Option<&Card>),
    sink: &dyn Sink,
) -> Result<(), String> {
    if let Some(problem) = linux_name_problem(&settings.user) {
        return Err(problem);
    }
    let stage2 = second_stage(iso, iso_root, distro)?;
    let files = files_disk(disk_path);
    if files.exists() {
        return Err(format!("{} is there already, and prepare never writes over a disk.", files.display()));
    }
    let made = make(
        settings,
        disk_path,
        &files,
        (iso, iso_root),
        (distro, stage2.as_deref()),
        (card, room_for),
        sink,
    );
    if made.is_err() {
        // Half-made disks would only be refused by the next run, so they go.
        let _ = fs::remove_file(disk_path);
        let _ = fs::remove_file(&files);
    }
    made
}

/// Where Fedora's installer finds its second stage, as the ISO's own menu says. The others need none. An ISO
/// without what the install starts from is refused.
#[allow(clippy::disallowed_methods)] // the host's own ISO, not a guest's disk
pub(super) fn second_stage(iso: &Path, iso_root: &Path, distro: Distro) -> Result<Option<String>, String> {
    for needed in linux_boot::needed(distro) {
        if !iso_root.join(needed).is_file() {
            return Err(format!("{} has no {needed}, which the install starts from.", iso.display()));
        }
    }
    match distro {
        Distro::Ubuntu | Distro::Debian | Distro::Arch => Ok(None),
        Distro::Fedora => fs::read_to_string(iso_root.join(fedora::ISO_MENU))
            .ok()
            .and_then(|menu| fedora::stage2(&menu))
            .map(Some)
            .ok_or_else(|| format!("{}'s menu doesn't say where its installer is.", iso.display())),
    }
}

#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn make(
    settings: &PrepareSettings,
    disk_path: &Path,
    files: &Path,
    iso: (&Path, &Path),
    (distro, stage2): (Distro, Option<&str>),
    (card, room_for): (Option<&Card>, Option<&Card>),
    sink: &dyn Sink,
) -> Result<(), String> {
    sink.note(format!(
        "Making {} ({} GB at most), for {}'s installer to fill.",
        disk_path.display(),
        settings.size_gb,
        distro.name()
    ));
    disk::create_vhdx(disk_path, settings.size_gb * BYTES_PER_GB).map_err(|error| error.to_string())?;

    // It grows as it's filled, so room that nothing is in yet takes next to none of the host's disk.
    let size = files_disk_bytes(card.or(room_for));
    sink.note(format!("Making its files disk, {} ({} GB).", files.display(), size / BYTES_PER_GB));
    disk::create_vhdx(files, size).map_err(|error| error.to_string())?;
    let attached = attach_new(files)?;
    // No drive letter: the volume is written by its own path, as at every start (refresh_disk). A
    // letter given here stayed taken after the disk was detached (seen: none left after nine makes).
    diskpart(&attached, &format!("create partition efi\nformat quick fs=fat32 label=\"{LABEL}\"\n"), &[])?;
    let found = volumes(&attached)?;
    let [volume] = found.as_slice() else {
        return Err(format!(
            "{} has {} volumes after formatting, and one was made.",
            files.display(),
            found.len()
        ));
    };
    let root = volume.root.clone();
    let guest = GuestVolume::open(&root).map_err(|error| format!("{}: {error}", root.display()))?;
    fill(&guest, settings, disk_path, iso, (distro, stage2), card, sink)
}

/// All that a new machine has on its files disk, whose volume is `guest`, and beside its own disk.
pub(super) fn fill(
    guest: &GuestVolume,
    settings: &PrepareSettings,
    disk_path: &Path,
    (iso, iso_root): (&Path, &Path),
    (distro, stage2): (Distro, Option<&str>),
    card: Option<&Card>,
    sink: &dyn Sink,
) -> Result<(), String> {
    let name = distro.name();
    let release = linux_boot::installer_files(guest, distro, iso_root, stage2)?;
    if let Some(desktop) = settings.desktop {
        desktop_files(guest, desktop, distro, release, sink)?;
    }
    let password = new_password()?;
    write(guest, ACCOUNT, &account(&settings.user, &password))?;
    refresh(guest, card, &[], sink)?;

    Record {
        guest: Guest::Linux,
        installer: Some(iso.to_owned()),
        desktop: settings.desktop,
        ..Record::default()
    }
    .save(disk_path)?;
    write_account(disk_path, &settings.user, &password, sink)?;
    sink.note(format!(
        "It's ready. The first boot installs {name}, which takes a while, and then the machine turns \
         itself off. The boot after that starts it."
    ));
    Ok(())
}

/// What a desktop needs that Ubuntu's archive hasn't: Guesthouse's Mesa and the presenter, built for
/// one Ubuntu release, beside the service in `guest\linux-desktop\ubuntu-RELEASE`. The installer
/// copies them in (`desktop.sh`) and they're taken off the files disk with the account.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn desktop_files(
    guest: &GuestVolume,
    desktop: Desktop,
    distro: Distro,
    release: Option<String>,
    sink: &dyn Sink,
) -> Result<(), String> {
    let distro_name = distro.name();
    let release = release.ok_or_else(|| {
        format!("The image doesn't say which {distro_name} it is, so it can't have a desktop.")
    })?;
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(DESKTOP_FILES)));
    let built = beside
        .as_ref()
        .map(|files| files.join(format!("{}-{release}", distro.word())))
        .filter(|folder| DESKTOP_PAYLOAD.iter().all(|name| folder.join(name).is_file()));
    let to = Path::new(GUEST_SCRIPTS).join(DESKTOP_FOLDER);
    let copy = |from: &Path, name: &str| {
        guest.copy_in(&from.join(name), to.join(name)).map_err(|error| error.to_string())
    };
    if let Some(folder) = built {
        for name in DESKTOP_PAYLOAD {
            copy(&folder, name)?;
        }
    } else {
        // No build of Guesthouse's Mesa for this release: the guest builds it as it installs, from
        // upstream Mesa and the patches, with the script the release builds are made with.
        let source = beside
            .map(|files| files.join(DESKTOP_SOURCE))
            .filter(|folder| folder.join(DESKTOP_PAYLOAD[1]).is_file() && folder.join(MESA_BUILD).is_file())
            .ok_or_else(|| {
                format!("{distro_name} {release} can't have a desktop yet: no desktop files for it are beside the service.")
            })?;
        copy(&source, DESKTOP_PAYLOAD[1])?;
        copy(&source, MESA_BUILD)?;
        let patches = source.join(MESA_PATCHES);
        let mut names: Vec<_> = fs::read_dir(&patches)
            .map_err(|error| format!("{}: {error}", patches.display()))?
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().ends_with(".patch"))
            .collect();
        names.sort();
        for name in names {
            guest
                .copy_in(&patches.join(&name), to.join(MESA_PATCHES).join(&name))
                .map_err(|error| error.to_string())?;
        }
        sink.note(format!("Guesthouse's Mesa is built on the guest as it installs, as {distro_name} {release} has no build of it here."));
    }
    write(guest, DESKTOP_CHOICE, &format!("{}\n", desktop.word()))?;
    let name = match desktop {
        Desktop::Gnome => "GNOME",
        Desktop::Plasma => "KDE Plasma",
        Desktop::Sway => "Sway",
        Desktop::Hyprland => "Hyprland",
    };
    sink.note(format!(
        "It will have {name} on {distro_name} {release}, from {distro_name}'s own packages as it installs."
    ));
    Ok(())
}

/// Brings the host's GPU files on the files disk up to date with the host's, while no machine has
/// the disk open. Only the disk prepare made is touched: one FAT32 volume labelled CIDATA. The
/// guest has the disk read-only, so its installer can't take its account and answer file off it
/// once it has installed, and they're taken off here, at the first start once `record` says so.
pub fn refresh_disk(
    files: &Path,
    card: Option<&Card>,
    shares: &[Share],
    record: &Record,
    hosts: Option<&str>,
    sink: &dyn Sink,
) -> Result<(), String> {
    super::is_on_nothing(files, "Put a copy of this file back.")?;
    let mut attached = VirtualDisk::open(files, Kind::Vhdx).map_err(|error| error.to_string())?;
    attached.attach(false).map_err(|error| error.to_string())?;
    let found = volumes(&attached)?;
    let [volume] = found.as_slice() else {
        return Err(format!(
            "{} has {} volumes, and the files disk Guesthouse makes has one. It was left as it is.",
            files.display(),
            found.len()
        ));
    };
    let guest = GuestVolume::open(&volume.root).map_err(|error| format!("{}: {error}", files.display()))?;
    let made = guest.file_system().map_err(|error| format!("{}: {error}", files.display()))?;
    if made.name != FILE_SYSTEM || !made.label.eq_ignore_ascii_case(LABEL) {
        return Err(format!(
            "{} isn't the files disk Guesthouse made: its volume is {} labelled \"{}\", not {FILE_SYSTEM} \
             labelled {LABEL}. It was left as it is.",
            files.display(),
            made.name,
            made.label
        ));
    }
    bring_up_to_date(&guest, card, shares, record, hosts, sink)
}

/// What [`refresh_disk`] does once it's certain of the volume.
pub(super) fn bring_up_to_date(
    guest: &GuestVolume,
    card: Option<&Card>,
    shares: &[Share],
    record: &Record,
    hosts: Option<&str>,
    sink: &dyn Sink,
) -> Result<(), String> {
    if record.installed {
        take_off_the_installers(guest)?;
    }
    // Who may sign in by SSH besides the loopback. With nothing to tell, the file goes, and only the
    // loopback may.
    match hosts {
        Some(text) => write(guest, HOSTS, text)?,
        None => {
            let _ = guest.remove_file(HOSTS);
        }
    }
    match &record.copy {
        Some(number) => write(guest, COPY, &format!("{number}\n"))?,
        None => {
            let _ = guest.remove_file(COPY);
        }
    }
    refresh(guest, card, shares, sink)
}

/// Takes off the files disk what was for the installer alone. What starts the installer is part of that: a firmware
/// that can't start the machine's own disk may look for a loader on every other, and the installer would empty it.
fn take_off_the_installers(guest: &GuestVolume) -> Result<(), String> {
    let gone = |removed: io::Result<()>| match removed {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    };
    for path in [LOADER, ACCOUNT, USER_DATA, fedora::KICKSTART] {
        gone(guest.remove_file(path))?;
    }
    // The desktop's files, about 25 MB.
    gone(guest.remove_tree(Path::new(GUEST_SCRIPTS).join(DESKTOP_FOLDER)))
}

/// The GPU files on the files disk at `root`. WSL's own libraries go first and the driver's on top,
/// as WSL lays one over the other. Only the card's driver folder is kept, so an old driver's goes.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn refresh(
    guest: &GuestVolume,
    card: Option<&Card>,
    shares: &[Share],
    sink: &dyn Sink,
) -> Result<(), String> {
    // The guest runs its scripts from here at every start, so these are always this build's.
    for (path, text) in FILES.iter().filter(|(path, _)| path.starts_with(GUEST_SCRIPTS)) {
        write(guest, path, &unix_text(text))?;
    }
    // gpu.sh mounts the shares it names, and unmounts those it doesn't.
    if shares.is_empty() {
        let _ = guest.remove_file(SHARE);
    } else {
        write(guest, SHARE, &share_lines(shares))?;
    }
    let lib = Path::new(WSL_LIB);
    for source in library_folders().into_iter().filter(|folder| folder.is_dir()) {
        let copied = copy_folder(&source, guest, lib).map_err(|error| error.to_string())?;
        sink.note(format!(
            "{}: {} files copied, {} already there.",
            source.display(),
            copied.copied,
            copied.kept
        ));
    }
    if !guest.is_file(lib.join(DXCORE)) {
        sink.problem(format!(
            "This host has no {DXCORE}, which comes with WSL, so nvidia-smi and CUDA won't run in the \
             guest. Installing WSL gives it."
        ));
    }

    refresh_driver(guest, card, sink)
}

/// The card's driver folder under `wsl\drivers`, and no other. An old driver goes first: the disk
/// was sized for one driver, and after an update the two don't fit.
fn refresh_driver(guest: &GuestVolume, card: Option<&Card>, sink: &dyn Sink) -> Result<(), String> {
    let drivers = Path::new(WSL_DRIVERS);
    guest.create_dir_all(drivers).map_err(|error| error.to_string())?;
    let Some(folder) = card.and_then(|card| card.driver_folder.as_deref()) else { return Ok(()) };
    let name = folder.file_name().expect("a driver folder has a name");
    for (entry, kind) in guest.read_dir(drivers).map_err(|error| error.to_string())? {
        if entry != name && matches!(kind, Entry::Folder | Entry::Link) {
            guest.remove_tree(drivers.join(&entry)).map_err(|error| error.to_string())?;
        }
    }
    let copied = copy_folder(folder, guest, &drivers.join(name)).map_err(|error| error.to_string())?;
    sink.note(format!(
        "Driver {}: {} files copied, {} already there.",
        name.to_string_lossy(),
        copied.copied,
        copied.kept
    ));
    Ok(())
}

/// Where the host keeps the libraries a guest's /usr/lib/wsl/lib needs: WSL's own (DXCore and
/// D3D12), then those the GPU's driver puts there for WSL.
fn library_folders() -> [PathBuf; 2] {
    let programs = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .unwrap_or_else(|| r"C:\Program Files".into());
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    [PathBuf::from(programs).join(r"WSL\lib"), PathBuf::from(windows).join(r"System32\lxss\lib")]
}

/// Room for the GPU files with some to spare, in whole GB, within what diskpart can format as FAT32.
fn files_disk_bytes(card: Option<&Card>) -> u64 {
    let driver = card.and_then(|card| card.driver_folder.as_deref());
    let needed: u64 = library_folders()
        .iter()
        .chain(driver.map(Path::to_path_buf).iter())
        .map(|folder| size_of_folder(folder))
        .sum();
    let gb = (needed + HEADROOM_BYTES).div_ceil(BYTES_PER_GB);
    gb.clamp(SMALLEST_FILES_DISK_GB, LARGEST_FILES_DISK_GB) * BYTES_PER_GB
}

#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn size_of_folder(folder: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(folder) else { return 0 };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => size_of_folder(&entry.path()),
            Ok(_) => entry.metadata().map_or(0, |metadata| metadata.len()),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_comes_from_the_isos_disk_info() {
        let server = "Ubuntu-Server 26.04.1 LTS \"Resolute Raccoon\" - Release amd64 (20260801)";
        assert_eq!(super::linux_boot::ubuntu_release(server).as_deref(), Some("26.04"));
        assert_eq!(super::linux_boot::ubuntu_release("Ubuntu 24.04 LTS").as_deref(), Some("24.04"));
        assert_eq!(super::linux_boot::ubuntu_release("Guesthouse's files disk"), None);
        assert_eq!(super::linux_boot::ubuntu_release(""), None);
    }

    #[test]
    fn the_files_disk_is_never_smaller_or_larger_than_fat32_allows() {
        let size = files_disk_bytes(None);
        assert!(
            (SMALLEST_FILES_DISK_GB * BYTES_PER_GB..=LARGEST_FILES_DISK_GB * BYTES_PER_GB).contains(&size)
        );
        assert_eq!(size % BYTES_PER_GB, 0);
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;
    use crate::events::Kept;
    use crate::guest::arch;
    use crate::guest::linux::BOOT_FILES;
    use crate::windows::tests::junction;

    /// A folder standing in for the files disk's volume, one for the host's own files beside it,
    /// and a card whose driver folder is there too.
    fn scratch(name: &str) -> (PathBuf, PathBuf, PathBuf, Card) {
        let base = std::env::temp_dir().join(format!("gh-files-links-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, host) = (base.join("volume"), base.join("host"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&host).unwrap();
        let driver = base.join(r"store\card.inf_amd64_0123456789abcdef");
        fs::create_dir_all(&driver).unwrap();
        fs::write(driver.join("card.dll"), "driver").unwrap();
        let card = Card {
            name: "Card".into(),
            instance_id: r"PCI\VEN_10DE&DEV_0000".into(),
            interface_path: String::new(),
            service: "card".into(),
            driver_folder: Some(driver),
            memory: None,
        };
        (base, root, host, card)
    }

    #[test]
    fn a_guest_that_is_set_up_has_nothing_left_that_starts_its_installer() {
        let (base, root, _, _) = scratch("installers");
        let guest = GuestVolume::open(&root).unwrap();
        for path in [LOADER, ACCOUNT, r"guesthouse\start.sh"] {
            write(&guest, path, "there").unwrap();
        }
        // The second time there is nothing to take off.
        for _ in 0..2 {
            take_off_the_installers(&guest).unwrap();
            assert!(!root.join(LOADER).exists() && !root.join(ACCOUNT).exists());
            assert!(root.join(r"guesthouse\start.sh").exists());
        }
        // Each installer's is where that is.
        assert_eq!((BOOT_FILES[0].1, arch::LOADER.1), (LOADER, LOADER));
        drop(guest);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_wsl_folder_that_is_a_link_has_nothing_copied_into_or_removed_from_what_it_names() {
        let (base, root, host, card) = scratch("drivers");
        fs::create_dir_all(host.join(r"drivers\Alice\Documents")).unwrap();
        fs::write(host.join(r"drivers\Alice\Documents\letter.txt"), "the host's own").unwrap();
        junction(&root.join("wsl"), &host);
        let guest = GuestVolume::open(&root).unwrap();

        let refreshed = refresh(&guest, Some(&card), &[], &Kept::default());
        assert_eq!(
            fs::read_to_string(host.join(r"drivers\Alice\Documents\letter.txt")).unwrap(),
            "the host's own"
        );
        let names: Vec<_> = fs::read_dir(&host).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["drivers"], "nothing was copied through the link");
        assert!(refreshed.is_err());

        drop(guest);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_script_that_is_a_link_to_a_host_file_leaves_the_file_as_it_was() {
        let (base, root, host, _) = scratch("script");
        let hosts_own = host.join("settings.ini");
        fs::write(&hosts_own, "the host's own").unwrap();
        fs::create_dir_all(root.join("guesthouse")).unwrap();
        std::os::windows::fs::symlink_file(&hosts_own, root.join(r"guesthouse\gpu.sh")).unwrap();
        let guest = GuestVolume::open(&root).unwrap();

        let refreshed = refresh(&guest, None, &[], &Kept::default());
        assert_eq!(fs::read_to_string(&hosts_own).unwrap(), "the host's own");
        assert!(refreshed.is_err());

        drop(guest);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn an_old_driver_goes_and_the_cards_own_is_copied_in() {
        let (base, root, _, card) = scratch("driver-update");
        let old = root.join(r"wsl\drivers\card.inf_amd64_fedcba9876543210");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("card.dll"), "the old driver").unwrap();
        let guest = GuestVolume::open(&root).unwrap();

        refresh_driver(&guest, Some(&card), &Kept::default()).unwrap();
        assert!(!old.exists(), "the old driver went");
        let new = root.join(r"wsl\drivers\card.inf_amd64_0123456789abcdef\card.dll");
        assert_eq!(fs::read_to_string(new).unwrap(), "driver");

        drop(guest);
        let _ = fs::remove_dir_all(base);
    }
}

#[cfg(test)]
mod host_tests {
    use super::*;
    use crate::events::Kept;

    /// Reads this host's own WSL and driver libraries, so it's run by hand only.
    #[test]
    #[ignore = "copies this host's WSL libraries"]
    fn the_files_disk_gets_wsl_and_the_drivers_libraries_with_dxcore() {
        let root = std::env::temp_dir().join(format!("gh-files-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let guest = GuestVolume::open(&root).unwrap();
        refresh(&guest, None, &[], &Kept::default()).unwrap();
        let lib = root.join(WSL_LIB);
        assert!(lib.join(DXCORE).is_file(), "WSL's DXCore");
        assert!(lib.join("libcuda.so.1").is_file(), "the driver's CUDA");
        assert!(lib.join("nvidia-smi").is_file(), "the driver's nvidia-smi");
        assert!(root.join(WSL_DRIVERS).is_dir());
        refresh(&guest, None, &[], &Kept::default()).unwrap();
        drop(guest);
        let _ = fs::remove_dir_all(root);
    }
}
