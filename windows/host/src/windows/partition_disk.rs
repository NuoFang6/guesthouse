//! A guest's disk made from some of a host drive's partitions, so a guest can start the system
//! installed on them while the host keeps the drive's other partitions, as Hyper-V passes through
//! only whole disks. The partitions are locked for the run; Guesthouse's iSCSI target serves the
//! disk made around them (`guesthouse_drive_layout`) on 127.0.0.1 only, to Windows' initiator
//! only (the connection's owner is its service's process, or the kernel), with a CHAP secret made
//! for the run; Windows' own initiator logs in, so the disk becomes one
//! Windows has; it's set offline, and only then does it show its partitions, so the host never
//! finds anything on it to mount. HCS passes that disk through. Windows tells the disk only by a
//! number, so it's asked what it is each time before the number is used (`own_drive`). All of it goes
//! when this is dropped.

use super::own_drive::{HostDrives, OwnDrive};
use crate::drive_setup::check::guid_words;
use guesthouse_control::{HostDrive, HostPartition};
use guesthouse_drive_layout::{DeviceError, Layout, LayoutDevice, PartIo, Partition};
use guesthouse_hcs::iscsi::{self, SYSTEM_PROCESS};
use guesthouse_hcs::partitions::{self, Drive, Locked};
use guesthouse_iscsi_target::{BlockDevice, BlockError, Chap, Config, Ended};
use std::net::{SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// The start of every target's name; the machine's name ends it.
const TARGET_PREFIX: &str = "iqn.2026-12.com.ruxn.guesthouse:";
const CHAP_USER: &str = "guesthouse";
/// Windows takes a CHAP secret of 12 to 16 bytes without IPsec.
const SECRET_CHARACTERS: usize = 16;
/// How long Windows may take to show the disk once logged in.
const DISK_WAIT: Duration = Duration::from_secs(20);

/// Which partitions of which drive, by Windows' numbers for them.
pub use crate::settings::DriveChoice as Choice;

/// The most drives looked at for `host_drives`.
const MOST_DRIVES: u32 = 32;

/// What a partition's GPT type says it is, in words.
pub fn kind(type_guid: &[u8; 16]) -> &'static str {
    // The first four bytes as a GPT stores them (little-endian), which tell the common types apart.
    match u32::from_le_bytes([type_guid[0], type_guid[1], type_guid[2], type_guid[3]]) {
        0xC12A_7328 => "EFI system",
        0x4F68_BCE3 => "Linux root",
        0x0FC6_3DAF => "Linux data",
        0x933A_C7E1 => "Linux home",
        0x0657_FD6D => "Linux swap",
        0xBC13_C2FF => "Linux boot",
        0xEBD0_A0A2 => "Windows data",
        0xE3C9_E316 => "Microsoft reserved",
        0xDE94_BBA4 => "Windows recovery",
        _ => "Other",
    }
}

/// This host's GPT drives and their partitions, for the app to choose from.
pub fn host_drives() -> Vec<HostDrive> {
    (0..MOST_DRIVES).filter_map(|number| partitions::drive(number).ok()).map(|drive| listed(&drive)).collect()
}

/// `drive` as the app is shown it, with where Windows has its partitions mounted now.
fn listed(drive: &Drive) -> HostDrive {
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let system =
        format!("{}{}", system.trim_end_matches(std::path::MAIN_SEPARATOR), std::path::MAIN_SEPARATOR);
    let partitions: Vec<HostPartition> = drive
        .partitions
        .iter()
        .map(|part| HostPartition {
            number: part.number,
            size: part.length,
            kind: kind(&part.type_guid).to_owned(),
            name: part.name.clone(),
            mounted: guesthouse_hcs::disk::partition_mount_points(drive.number, part.number)
                .iter()
                .map(|point| point.display().to_string())
                .collect(),
            guid: guid_words(&part.guid),
            start: part.offset,
        })
        .collect();
    HostDrive {
        number: drive.number,
        name: if drive.name.is_empty() { format!("Drive {}", drive.number) } else { drive.name.clone() },
        size: drive.size,
        windows: partitions
            .iter()
            .any(|part| part.mounted.iter().any(|point| point.eq_ignore_ascii_case(&system))),
        partitions,
        serial: drive.serial.clone(),
        guid: guid_words(&drive.guid),
    }
}

/// The drive that `choice` is on now, told by what it is, and the choice with the numbers of now. What
/// comes back is all from one open drive, and fits.
pub(super) fn here(choice: &Choice) -> Result<(Choice, Drive), String> {
    let now = choice.here(&host_drives())?;
    let drive = partitions::drive(now.drive).map_err(|error| error.to_string())?;
    // The number could be another drive's since the list was made.
    Ok((choice.here(&[listed(&drive)])?, drive))
}

/// The choice of `partitions` of drive `number` as it is now, for one made and used at once.
pub fn choose(number: u32, partitions: &[u32]) -> Result<Choice, String> {
    let drive = partitions::drive(number).map_err(|error| error.to_string())?;
    listed(&drive).source(partitions).ok_or_else(|| format!("Drive {number} hasn't all of those partitions."))
}

/// The chosen partitions, locked, as the layout reads and writes them.
pub(super) struct Parts(Vec<Locked>);

impl PartIo for Parts {
    fn read(&self, index: usize, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
        self.0[index].read_at(offset, buffer)
    }

    fn write(&self, index: usize, offset: u64, buffer: &[u8]) -> std::io::Result<()> {
        self.0[index].write_at(offset, buffer)
    }

    fn flush(&self) -> std::io::Result<()> {
        self.0.iter().try_for_each(Locked::flush)
    }
}

/// The made disk as the target serves it.
struct Served {
    device: LayoutDevice<Parts>,
    physical_exponent: u8,
}

impl BlockDevice for Served {
    fn block_size(&self) -> u32 {
        self.device.layout().block_size()
    }

    fn blocks(&self) -> u64 {
        self.device.layout().blocks()
    }

    fn physical_exponent(&self) -> u8 {
        self.physical_exponent
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.device.read(lba, buffer).map_err(block_error)
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> Result<(), BlockError> {
        self.device.write(lba, buffer).map_err(block_error)
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.device.flush().map_err(block_error)
    }
}

fn block_error(error: DeviceError) -> BlockError {
    match error {
        DeviceError::OutOfRange => BlockError::OutOfRange,
        DeviceError::Refused => BlockError::Refused,
        DeviceError::Io(error) => BlockError::Failed(error.to_string()),
    }
}

/// A disk made from partitions, served and passed to Windows, until dropped.
pub struct PartitionDisk {
    /// What tells the disk apart from the host's other drives.
    own: OwnDrive,
    /// Windows' number for it, once it has it.
    number: Option<u32>,
    session: Option<iscsi::Session>,
    started_service: bool,
    stop: Arc<AtomicBool>,
    address: SocketAddr,
    listener: Option<JoinHandle<()>>,
}

/// Random bytes from the system's generator.
fn random(buffer: &mut [u8]) {
    guesthouse_hcs::host::random_bytes(buffer);
}

/// Letters and digits only, as an iSCSI name's last part takes.
fn target_name(machine: &str) -> String {
    let tail: String = machine
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() { character.to_ascii_lowercase() } else { '-' })
        .collect();
    format!("{TARGET_PREFIX}{tail}")
}

/// A serial number for one run, which no other drive has.
fn serial() -> String {
    let mut bytes = [0u8; 8];
    random(&mut bytes);
    format!("gh{:016x}", u64::from_le_bytes(bytes))
}

fn secret() -> Vec<u8> {
    const LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut bytes = [0u8; SECRET_CHARACTERS];
    random(&mut bytes);
    bytes.iter().map(|byte| LETTERS[*byte as usize % LETTERS.len()]).collect()
}

/// The layout around `chosen` of `drive`, in the drive's own blocks, and the new disk's GUID.
fn layout(drive: &Drive, chosen: &[&partitions::DrivePartition]) -> Result<(Layout, [u8; 16]), String> {
    let block = drive.block_size as u64;
    // The guest's disk has whole blocks only, and none that is partly another's.
    if let Some(part) = chosen.iter().find(|part| part.offset % block != 0 || part.length % block != 0) {
        return Err(format!(
            "Partition {} of drive {} isn't made of whole blocks of {block} bytes, so it can't be given to a \
             guest.",
            part.number, drive.number
        ));
    }
    let parts = chosen
        .iter()
        .map(|part| Partition {
            start: part.offset / block,
            blocks: part.length / block,
            type_guid: part.type_guid,
            guid: part.guid,
            attributes: part.attributes,
            name: part.name.clone(),
        })
        .collect();
    let mut disk_guid = [0u8; 16];
    random(&mut disk_guid);
    // A random GUID's version and variant, as RFC 9562 has them.
    disk_guid[7] = (disk_guid[7] & 0x0F) | 0x40;
    disk_guid[8] = (disk_guid[8] & 0x3F) | 0x80;
    let layout = Layout::new(drive.block_size, disk_guid, parts).map_err(|error| error.to_string())?;
    Ok((layout, disk_guid))
}

/// The partitions that `choice` tells, locked for as long as `parts` is held, and the disk around them.
pub(super) struct LockedDisk {
    pub(super) layout: Layout,
    pub(super) parts: Parts,
    disk_guid: [u8; 16],
    physical_exponent: u8,
}

/// Locks them, if they are still the ones that were chosen and Windows uses none of them. `note` hears of it.
pub(super) fn lock(choice: &Choice, note: &dyn Fn(String)) -> Result<LockedDisk, String> {
    let (choice, drive) = here(choice)?;
    let mut chosen = Vec::new();
    for number in &choice.partitions {
        let part = drive
            .partitions
            .iter()
            .find(|part| part.number == *number)
            .ok_or_else(|| format!("Drive {} has no partition {number}.", choice.drive))?;
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let windows_here = drive.partitions.iter().any(|other| {
            guesthouse_hcs::disk::partition_mount_points(choice.drive, other.number).iter().any(|point| {
                point.to_string_lossy().to_ascii_uppercase().starts_with(&system.to_ascii_uppercase())
            })
        });
        if windows_here {
            return Err(format!(
                "Windows runs from drive {}, so none of its partitions can be given to a guest.",
                choice.drive
            ));
        }
        let mounted = guesthouse_hcs::disk::partition_mount_points(choice.drive, *number);
        if !mounted.is_empty() {
            return Err(format!(
                "Partition {number} of drive {} is mounted at {}, so Windows uses it. Only partitions Windows \
                 doesn't mount can be given to a guest.",
                choice.drive,
                mounted.iter().map(|point| point.display().to_string()).collect::<Vec<_>>().join(", ")
            ));
        }
        chosen.push(part);
    }
    let (layout, disk_guid) = layout(&drive, &chosen)?;
    let locked = chosen
        .iter()
        .map(|part| Locked::open(&drive, part).map_err(|error| error.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    note(format!(
        "Partitions {:?} of drive {} are locked for this run: {} blocks of {} bytes in the guest's disk.",
        choice.partitions,
        choice.drive,
        layout.blocks(),
        layout.block_size()
    ));
    let physical_exponent = (drive.physical_block_size / drive.block_size).max(1).trailing_zeros() as u8;
    Ok(LockedDisk { layout, parts: Parts(locked), disk_guid, physical_exponent })
}

/// Serves the partitions that `choice` tells as a disk of their own, for the machine `machine`, and
/// gives Windows that disk. `note` hears each step.
pub fn serve(choice: &Choice, machine: &str, note: &dyn Fn(String)) -> Result<PartitionDisk, String> {
    let LockedDisk { layout, parts, disk_guid, physical_exponent } = lock(choice, note)?;
    let served = Arc::new(Served { device: LayoutDevice::new(layout, parts), physical_exponent });

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("The disk's target can't listen: {error}"))?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let secret = secret();
    let config = Config {
        target_name: target_name(machine),
        address: address.to_string(),
        serial: serial(),
        id: u64::from_le_bytes(disk_guid[..8].try_into().unwrap_or_default()),
        chap: Some(Chap { user: CHAP_USER.to_owned(), secret: secret.clone() }),
        random,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let mut disk = PartitionDisk {
        own: OwnDrive {
            serial: config.serial.clone(),
            naa: guesthouse_iscsi_target::naa(config.id),
            bytes: served.blocks() * u64::from(served.block_size()),
        },
        number: None,
        session: None,
        started_service: false,
        stop: Arc::clone(&stop),
        address,
        listener: None,
    };
    disk.started_service = iscsi::start_service().map_err(|error| error.to_string())?;
    let initiator = iscsi::service_process()
        .ok_or_else(|| format!("{}, Windows' iSCSI initiator, isn't running.", iscsi::SERVICE))?;
    disk.listener = Some({
        let (served, config) = (Arc::clone(&served), config.clone());
        thread::spawn(move || accept(listener, served, config, stop, initiator))
    });
    let session = iscsi::log_in(&config.target_name, address.port(), CHAP_USER, &secret)
        .map_err(|error| error.to_string())?;
    let session = disk.session.insert(session);
    let number = session.disk_number(DISK_WAIT).map_err(|error| error.to_string())?;
    if let Err(reason) = disk.own.set_offline(&HostDrives, number, true) {
        return Err(disk.refuse(&reason));
    }
    disk.number = Some(number);
    served.device.show();
    note(format!("Windows has the guest's disk as drive {number}, offline, for the machine alone."));
    Ok(disk)
}

/// Takes connections until stopped, each served on a thread of its own: only those of Windows'
/// initiator, whose service runs in process `initiator`.
fn accept(listener: TcpListener, served: Arc<Served>, config: Config, stop: Arc<AtomicBool>, initiator: u32) {
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else { continue };
        match owner(&stream) {
            Some(process) if process == initiator || process == SYSTEM_PROCESS => {}
            other => {
                eprintln!(
                    "The guest's disk turned away a connection from process {other:?}: only Windows' initiator \
                     (process {initiator}) or the kernel may connect."
                );
                continue;
            }
        }
        let (served, config) = (Arc::clone(&served), config.clone());
        thread::spawn(move || {
            let _ = stream.set_nodelay(true);
            let Ok(reader) = stream.try_clone() else { return };
            if let Ok(Ended::Refused(why)) =
                guesthouse_iscsi_target::serve(reader, stream, served.as_ref(), &config)
            {
                eprintln!("The guest's disk refused a login: {why}");
            }
        });
    }
}

/// The process holding the connection's other end.
fn owner(stream: &TcpStream) -> Option<u32> {
    match (stream.peer_addr(), stream.local_addr()) {
        (Ok(SocketAddr::V4(peer)), Ok(SocketAddr::V4(local))) => {
            iscsi::connection_owner(SocketAddrV4::new(*peer.ip(), peer.port()), local)
        }
        _ => None,
    }
}

impl PartitionDisk {
    /// The disk as `\\.\PhysicalDrive3`, for HCS, if that still leads to it. So it's asked for each time
    /// before it's given to anybody, and not kept. If it leads elsewhere, Windows is logged out.
    pub fn path(&mut self) -> Result<String, String> {
        let number = self.check().map_err(|reason| self.refuse(&reason))?;
        Ok(format!(r"\\.\PhysicalDrive{number}"))
    }

    /// Windows' number for this disk, if it still leads to it.
    pub fn check(&self) -> Result<u32, String> {
        let number = self.number.ok_or("Windows doesn't have the guest's disk.")?;
        self.own.check(&HostDrives, number)?;
        Ok(number)
    }

    /// Logs Windows out, and says so and why.
    pub fn refuse(&mut self, reason: &str) -> String {
        self.number = None;
        let out = match self.session.take().map(iscsi::Session::log_out) {
            None | Some(Ok(())) => "Windows is logged out of the guest's disk again.".to_owned(),
            Some(Err(error)) => error.to_string(),
        };
        format!("{reason} The machine wasn't started. {out}")
    }
}

impl Drop for PartitionDisk {
    fn drop(&mut self) {
        if let Some(session) = self.session.take()
            && let Err(error) = session.log_out()
        {
            eprintln!("{error}");
        }
        self.stop.store(true, Ordering::SeqCst);
        // The listener waits in accept; a connection of our own wakes it to see the stop.
        let _ = TcpStream::connect(self.address);
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
        if self.started_service
            && let Err(error) = iscsi::stop_service()
        {
            eprintln!("{error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_name_takes_only_letters_digits_and_dashes() {
        assert_eq!(target_name("Arch on Disk 1"), "iqn.2026-12.com.ruxn.guesthouse:arch-on-disk-1");
    }

    /// The drives are only asked, which needs no rights: nothing on them is read.
    #[test]
    fn the_hosts_own_drives_are_found_by_what_they_are_whatever_number_was_kept() {
        for drive in host_drives() {
            let numbers: Vec<u32> = drive.partitions.iter().map(|part| part.number).collect();
            if numbers.is_empty() {
                continue;
            }
            let chosen = choose(drive.number, &numbers).unwrap();
            let (found, told) = here(&Choice { drive: drive.number + 1, ..chosen.clone() }).unwrap();
            assert_eq!((found, told.number), (chosen.clone(), drive.number));
            let mut other = chosen.clone();
            other.identity.as_mut().unwrap().serial.push('x');
            assert!(here(&other).unwrap_err().contains("it has another serial number"));
            assert!(here(&Choice::numbered(drive.number, &numbers)).unwrap_err().contains("Only the number"));
        }
    }

    /// A drive that is only told of. Nothing is asked of one here.
    fn told(block_size: u32, places: &[(u64, u64)]) -> Drive {
        let partitions = (1..).zip(places).map(|(number, &(offset, length))| partitions::DrivePartition {
            number,
            offset,
            length,
            type_guid: [1; 16],
            guid: [number as u8; 16],
            attributes: 0,
            name: String::new(),
        });
        Drive {
            number: 7,
            name: String::new(),
            serial: String::new(),
            guid: [0; 16],
            block_size,
            physical_block_size: 4096,
            size: 1 << 30,
            partitions: partitions.collect(),
        }
    }

    #[test]
    fn a_partition_is_given_in_the_drives_own_whole_blocks_or_not_at_all() {
        let of = |drive: &Drive| layout(drive, &drive.partitions.iter().collect::<Vec<_>>());
        const MIB: u64 = 1 << 20;
        for block in [512, 4096] {
            let (made, _) = of(&told(block, &[(MIB, MIB), (4 * MIB, 2 * MIB)])).unwrap();
            let places: Vec<_> = made.partitions().iter().map(|part| (part.start, part.blocks)).collect();
            let in_blocks = |bytes: u64| bytes / u64::from(block);
            assert_eq!(made.block_size(), block);
            assert_eq!(places, [(in_blocks(MIB), in_blocks(MIB)), (in_blocks(4 * MIB), in_blocks(2 * MIB))]);
        }
        // Whole blocks of 512 bytes, and none of 4096.
        for odd in [(MIB + 512, MIB), (MIB, MIB + 512)] {
            assert!(of(&told(512, &[odd])).is_ok());
            let refused = of(&told(4096, &[odd])).unwrap_err();
            assert!(
                refused.contains("Partition 1 of drive 7 isn't made of whole blocks of 4096"),
                "{refused}"
            );
        }
    }

    #[test]
    fn each_runs_disk_has_a_serial_number_of_its_own() {
        let made = serial();
        assert!(made.len() == 18 && made.starts_with("gh"), "{made}");
        assert_ne!(made, serial());
    }

    #[test]
    fn a_secret_is_sixteen_plain_characters() {
        let made = secret();
        assert_eq!(made.len(), 16);
        assert!(made.iter().all(u8::is_ascii_alphanumeric));
        assert_ne!(made, secret());
    }
}
