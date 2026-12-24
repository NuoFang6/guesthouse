//! The reading and writing behind `drive_setup` (Windows host, "Start from a drive"): what is on a
//! drive machine's partitions, read without mounting the system's root (the EFI partition's files
//! through its volume, which needs no drive letter, and the first blocks of the others); and the
//! small FAT disk (GHSETUP) the setup's one boot starts from, with copies of the system's boot files
//! and the setup's files. The EFI partition is only read. Not yet run against a real drive.

use super::prepare::{BYTES_PER_GB, attach_new, diskpart, file_disk_number, write};
use super::{partition_disk, volumes};
use crate::drive_setup::check::{self, EspTree, Found, HEAD_BYTES, PartFacts};
use crate::drive_setup::entry::Boot;
use crate::drive_setup::setup_disk::{self, Content};
use crate::drive_setup::{BOOTSTRAP_SCRIPT, SCRIPTS, SETUP_LABEL, grub_image, plan};
use crate::events::Sink;
use crate::guest::linux::FILES;
use guesthouse_control::Support;
use guesthouse_hcs::disk::{self, VirtualDisk};
use guesthouse_hcs::drivers::copy_folder;
use guesthouse_hcs::gpu::Card;
use guesthouse_hcs::guest_volume::{Entry, GuestVolume};
use guesthouse_hcs::partitions::{self, Locked};
use std::path::{Path, PathBuf};

pub use partition_disk::Choice;

/// How deep the EFI partition is read, and the most of a settings file kept.
const ESP_DEPTH: usize = 4;
const TEXT_BYTES: u64 = 64 * 1024;
/// The most of a GRUB image read to see what it carries: a distribution's is a few MiB.
const GRUB_BYTES: u64 = 16 << 20;
/// The setup's disk: the GPU files are most of it, as on a normal guest's files disk.
const SETUP_DISK_GB: u64 = 8;

/// The setup's disk for the machine whose (absent) disk is `disk`, beside its record.
pub fn setup_disk(disk: &Path) -> PathBuf {
    disk.with_file_name("drive-setup.vhdx")
}

/// The manifest the last setup left, kept beside the machine's record for the removal's list.
pub fn kept_manifest(disk: &Path) -> PathBuf {
    disk.with_file_name("drive-setup-manifest.txt")
}

/// What is on the partitions `choice` names, and whether Guesthouse can set it up. Reads only.
pub fn check(choice: &Choice) -> Result<Found, String> {
    let drive = partitions::drive(choice.drive).map_err(|error| error.to_string())?;
    let mut parts = Vec::new();
    for number in &choice.partitions {
        let part = drive
            .partitions
            .iter()
            .find(|part| part.number == *number)
            .ok_or_else(|| format!("Drive {} has no partition {number}.", choice.drive))?;
        let head =
            partitions::read_head(choice.drive, *number, HEAD_BYTES).map_err(|error| error.to_string())?;
        parts.push(PartFacts {
            number: *number,
            kind: partition_disk::kind(&part.type_guid).to_owned(),
            part_uuid: check::guid_words(&part.guid),
            fs: check::file_system(&head),
        });
    }
    let esp = parts.iter().find(|part| part.kind == "EFI system").map(|part| part.number);
    let tree = match esp {
        Some(number) => Some(with_esp(choice.drive, number, |volume| Ok(read_esp(volume)))?),
        None => None,
    };
    Ok(check::classify(tree.as_ref(), &parts))
}

/// Runs `work` on the EFI partition's volume, reached by its own path: nothing is given a letter.
fn with_esp<T>(
    drive: u32,
    number: u32,
    work: impl FnOnce(&GuestVolume) -> Result<T, String>,
) -> Result<T, String> {
    let root = disk::partition_volume(drive, number)
        .ok_or_else(|| format!("Windows has no volume for partition {number} of drive {drive}."))?;
    let volume = GuestVolume::open(&root).map_err(|error| format!("{}: {error}", root.display()))?;
    work(&volume)
}

/// Every path on the EFI partition to `ESP_DEPTH`, with the text of its settings files and what its
/// GRUB images carry.
fn read_esp(volume: &GuestVolume) -> EspTree {
    let mut tree = EspTree::default();
    let mut folders = vec![(PathBuf::new(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        let Ok(entries) = volume.read_dir(&folder) else { continue };
        for (name, kind) in entries {
            let path = folder.join(&name);
            let shown = path.to_string_lossy().replace('\\', "/");
            match kind {
                Entry::Folder if depth + 1 < ESP_DEPTH => folders.push((path, depth + 1)),
                Entry::Folder | Entry::Link => {}
                Entry::File { len, .. } => {
                    let lower = shown.to_ascii_lowercase();
                    let settings = lower.ends_with(".conf") || lower.ends_with(".cfg");
                    let text = (settings && len <= TEXT_BYTES)
                        .then(|| volume.read(&path, TEXT_BYTES).ok())
                        .flatten()
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                    tree.add(&shown, text);
                    if lower.ends_with("grubx64.efi") && len <= GRUB_BYTES {
                        let image =
                            volume.read(&path, GRUB_BYTES).ok().and_then(|bytes| grub_image::read(&bytes));
                        if let Some(image) = image {
                            tree.add_grub(&shown, image);
                        }
                    }
                }
            }
        }
    }
    tree
}

/// The chosen partitions the machine sees in the setup's start: all but the EFI partition, which
/// the setup's disk stands in for, so nothing in that boot can write it.
pub fn setup_choice(choice: &Choice) -> Result<Choice, String> {
    let drive = partitions::drive(choice.drive).map_err(|error| error.to_string())?;
    let kinds: Vec<(u32, &str)> =
        drive.partitions.iter().map(|part| (part.number, partition_disk::kind(&part.type_guid))).collect();
    let served = setup_disk::served_partitions(&choice.partitions, &kinds);
    if served.is_empty() {
        return Err("Only the EFI partition is chosen, and the setup's boot leaves it out.".into());
    }
    Ok(Choice { partitions: served, ..choice.clone() })
}

/// Readies the next start of the machine that starts from `choice` to set its system up (or, with
/// `remove`, to take the setup out): the setup's disk beside `disk`, which that start boots from.
/// The EFI partition is only read. Refused unless the check says Guesthouse can set it up (or, to
/// remove, finds the system's boot). The machine must be off, as its partitions are then free.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
pub fn arm(
    choice: &Choice,
    disk: &Path,
    remove: bool,
    card: Option<&Card>,
    sink: &dyn Sink,
) -> Result<(), String> {
    let found = check(choice)?;
    let (Some(esp), Some(boot)) = (found.esp, found.boot.as_ref()) else {
        return Err(found.check.line());
    };
    if !remove && found.check.support != Support::Supported {
        return Err(found.check.line());
    }
    let Some(serial) = found.esp_serial else {
        return Err("The EFI partition's FAT serial couldn't be read.".into());
    };
    let files = setup_disk(disk);
    let kept = kept_manifest(disk);
    let made = with_esp(choice.drive, esp, |esp_volume| {
        let setup =
            SetupDisk { boot, esp: esp_volume, serial, family: &found.check.family, remove, kept: &kept };
        make_setup_disk(&files, &setup, card, sink)
    });
    if let Err(error) = made {
        let _ = std::fs::remove_file(&files);
        return Err(error);
    }
    sink.note(format!(
        "The next start {} {}'s system and then turns the machine off. It boots from Guesthouse's own disk ({SETUP_LABEL}); the EFI partition isn't changed.",
        if remove { "takes Guesthouse's setup out of" } else { "sets up" },
        found.check.system
    ));
    Ok(())
}

/// The setup's disk is made on nothing, which is looked at each time before Windows opens it.
pub fn is_on_nothing(files: &Path) -> Result<(), String> {
    super::is_on_nothing(files, "Setting the system up for Guesthouse again makes this disk anew.")
}

/// After a start with the setup's disk: how the setup went, from its disk; the manifest kept beside
/// the record; and the disk gone. Nothing to do when the start had no setup's disk.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
pub fn finish(disk: &Path, sink: &dyn Sink) -> Result<(), String> {
    let files = setup_disk(disk);
    if !files.is_file() {
        return Ok(());
    }
    is_on_nothing(&files)?;
    let mut attached = VirtualDisk::open(&files, disk::Kind::Vhdx).map_err(|error| error.to_string())?;
    attached.attach(false).map_err(|error| error.to_string())?;
    let found = volumes(&attached)?;
    let [volume] = found.as_slice() else {
        return Err(format!("{} isn't the setup's disk.", files.display()));
    };
    let volume = GuestVolume::open(&volume.root).map_err(|error| error.to_string())?;
    let read = |name: &str| {
        volume.read(name, 4 << 20).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    let result = read("result").unwrap_or_else(|| "it didn't run, or didn't say how it went".into());
    if let Some(manifest) = read("manifest") {
        match plan::parse_manifest(&manifest) {
            Ok(changes) => {
                sink.note(format!("The system's list of Guesthouse's changes has {} lines.", changes.len()))
            }
            Err(error) => sink.problem(error),
        }
        std::fs::write(kept_manifest(disk), manifest).map_err(|error| error.to_string())?;
    }
    if let Some(log) = read("drive-setup.log") {
        let _ = std::fs::write(disk.with_file_name("drive-setup.log"), log);
    }
    drop(volume);
    drop(attached);
    if result.trim() == "ok" {
        sink.note("The setup inside the system ended well.");
    } else {
        sink.problem(format!("The setup inside the system: {}", result.trim()));
    }
    std::fs::remove_file(&files).map_err(|error| format!("{}: {error}", files.display()))
}

/// What goes on the setup's disk besides this build's own files.
struct SetupDisk<'a> {
    boot: &'a Boot,
    /// The system's EFI partition, which its boot files are copied from.
    esp: &'a GuestVolume,
    /// The EFI partition's FAT serial, which the disk takes.
    serial: u32,
    family: &'a str,
    remove: bool,
    /// The manifest the last setup left, kept beside the record.
    kept: &'a Path,
}

/// Makes the setup's disk: one FAT32 volume labelled GHSETUP, in a partition of the EFI type so the
/// firmware boots it, with the system's boot files copied from its EFI partition, the scripts,
/// `action`, dxgkrnl's and ghkms's sources, the desktop files beside the service and the host's GPU
/// files; then the EFI partition's FAT serial given to it.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn make_setup_disk(
    path: &Path,
    setup: &SetupDisk,
    card: Option<&Card>,
    sink: &dyn Sink,
) -> Result<(), String> {
    let _ = std::fs::remove_file(path);
    disk::create_vhdx(path, SETUP_DISK_GB * BYTES_PER_GB).map_err(|error| error.to_string())?;
    let attached = attach_new(path)?;
    diskpart(
        &attached,
        &format!("create partition efi\nformat quick fs=fat32 label=\"{SETUP_LABEL}\"\n"),
        &[],
    )?;
    let found = volumes(&attached)?;
    let [volume] = found.as_slice() else {
        return Err(format!("{} has no single volume.", path.display()));
    };
    let volume = GuestVolume::open(&volume.root).map_err(|error| error.to_string())?;
    for (to, content) in setup_disk::setup_files(setup.boot, &unix(BOOTSTRAP_SCRIPT)) {
        match content {
            Content::Text(text) => write(&volume, &to, &unix(&text))?,
            Content::Esp(from) => {
                let source = setup.esp.path().join(from.replace('/', "\\"));
                volume.copy_in(&source, &to).map_err(|error| format!("{}: {error}", source.display()))?;
            }
        }
    }
    for (name, text) in SCRIPTS {
        write(&volume, name, &unix(text))?;
    }
    write(&volume, "action", if setup.remove { "remove\n" } else { "install\n" })?;
    if setup.remove {
        // The system keeps its own manifest; this copy is for a system that lost it.
        if let Ok(kept) = std::fs::read_to_string(setup.kept) {
            write(&volume, "manifest-kept", &kept)?;
        }
    } else {
        for (from, text) in FILES.iter() {
            for (prefix, to) in [(r"guesthouse\dxgkrnl\", "dxgkrnl"), (r"guesthouse\ghkms\", "ghkms")] {
                if let Some(name) = from.strip_prefix(prefix) {
                    write(&volume, &format!("{to}/{name}"), &unix(text))?;
                }
            }
        }
        desktop_files(&volume, setup.family, sink)?;
        gpu_files(&volume, card, sink)?;
    }
    drop(volume);
    give_serial(&attached, setup.serial)?;
    drop(attached);
    Ok(())
}

/// Gives the setup's disk (`attached`, its one partition FAT32) the volume serial
/// `serial`: its partition is locked and dismounted, its boot sectors rewritten, and Windows mounts
/// it again when it's next opened. Only the setup's own new disk is written.
fn give_serial(attached: &VirtualDisk, serial: u32) -> Result<(), String> {
    /// Sectors are read past the system's cache, into memory aligned as the disk needs.
    #[repr(C, align(4096))]
    struct Sectors([u8; 64 * 1024]);
    let number = file_disk_number(attached)?;
    let drive = partitions::drive(number).map_err(|error| error.to_string())?;
    let [partition] = drive.partitions.as_slice() else {
        return Err(format!("Disk {number} isn't the setup's disk, with one partition."));
    };
    let locked = Locked::open(number, partition).map_err(|error| error.to_string())?;
    let mut sectors = Box::new(Sectors([0; 64 * 1024]));
    locked.read_at(0, &mut sectors.0).map_err(|error| format!("Reading the setup's disk: {error}"))?;
    setup_disk::with_fat_serial(&mut sectors.0, serial)?;
    locked.write_at(0, &sectors.0).map_err(|error| format!("Writing the setup's disk: {error}"))
}

/// The presenter, Mesa's build script and patches, and any of the host's Mesa builds for `family`,
/// from `guest\linux-desktop` beside the service, where a normal guest's come from.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn desktop_files(volume: &GuestVolume, family: &str, sink: &dyn Sink) -> Result<(), String> {
    let beside =
        std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(r"guest\linux-desktop")));
    let beside =
        beside.filter(|folder| folder.is_dir()).ok_or("The desktop files aren't beside the service.")?;
    let source = beside.join("source");
    let presenter = source.join("guesthouse-presenter");
    volume
        .copy_in(&presenter, "desktop/guesthouse-presenter")
        .map_err(|error| format!("{}: {error}", presenter.display()))?;
    copy_folder(&source, volume, Path::new("desktop/source")).map_err(|error| error.to_string())?;
    for entry in std::fs::read_dir(&beside).map_err(|error| error.to_string())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("{family}-")) && entry.path().join("ghkms-mesa.tar.gz").is_file() {
            copy_folder(&entry.path(), volume, &Path::new("desktop").join(&name))
                .map_err(|error| error.to_string())?;
            sink.note(format!("Guesthouse's Mesa built for {name} goes with it."));
        }
    }
    Ok(())
}

/// WSL's libraries and the card's driver folder, as a normal guest's files disk has them.
#[allow(clippy::disallowed_methods)] // the host's own files, not a guest's disk
fn gpu_files(volume: &GuestVolume, card: Option<&Card>, sink: &dyn Sink) -> Result<(), String> {
    let programs = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .unwrap_or_else(|| r"C:\Program Files".into());
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    for from in [PathBuf::from(programs).join(r"WSL\lib"), PathBuf::from(windows).join(r"System32\lxss\lib")]
    {
        if from.is_dir() {
            copy_folder(&from, volume, Path::new(r"wsl\lib")).map_err(|error| error.to_string())?;
        }
    }
    volume.create_dir_all(r"wsl\drivers").map_err(|error| error.to_string())?;
    match card.and_then(|card| card.driver_folder.as_deref()) {
        Some(folder) => {
            let name = folder.file_name().unwrap_or_default();
            copy_folder(folder, volume, &Path::new(r"wsl\drivers").join(name))
                .map_err(|error| error.to_string())?;
        }
        None => sink.problem("No card is given to the machine, so its driver's files aren't copied."),
    }
    Ok(())
}

/// Shell scripts with Linux's line ends, whatever the checkout has.
fn unix(text: &str) -> String {
    text.replace("\r\n", "\n")
}
