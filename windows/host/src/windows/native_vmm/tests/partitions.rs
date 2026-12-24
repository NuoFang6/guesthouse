//! A machine that starts from a drive's partitions, with files or memory in place of those. No drive is asked for here.

#[path = "../../../../../../shared/vmm/src/machine/windows_x86_64/tests/firmware/efi.rs"]
#[allow(dead_code)] // the VMM's tests have the rest
mod efi;

use super::*;
use crate::firmware_state::{of_hyper_v, variables};
use crate::settings::DriveChoice;
use crate::windows::native_vmm::partitions::{ForVmm, Partitions};
use guesthouse_drive_layout::{Layout, PartIo, Partition};
use guesthouse_vmm::storage::open_machine_disk;
use guesthouse_vmm::virtio::BlockBackend;
use guesthouse_vmm::{CliParseOutcome, MachineConfig};
use std::io;
use std::os::windows::io::IntoRawHandle;
use std::sync::atomic::AtomicU32;

const MIB: usize = 1 << 20;
/// Where the first starts, and what is between the two.
const FIRST: usize = MIB;
const GAP: usize = 2 * MIB;

/// Two partitions in memory, of a MiB each if a test doesn't say what is on them.
struct InMemory {
    parts: [Mutex<Vec<u8>>; 2],
    flushes: AtomicU32,
    /// Whether the drive was pulled out.
    is_gone: AtomicBool,
    /// Whether they are let go of.
    is_let_go: AtomicBool,
}

impl InMemory {
    fn new() -> Arc<Self> {
        assert_eq!(guest::disk().len(), MIB);
        Self::holding([vec![0x11; MIB], guest::disk()])
    }

    fn holding(parts: [Vec<u8>; 2]) -> Arc<Self> {
        Arc::new(Self {
            parts: parts.map(Mutex::new),
            flushes: AtomicU32::new(0),
            is_gone: AtomicBool::new(false),
            is_let_go: AtomicBool::new(false),
        })
    }

    fn is_there(&self) -> io::Result<()> {
        // ERROR_DEVICE_NOT_CONNECTED, as Windows says of a drive that was pulled out.
        if self.is_gone.load(Ordering::SeqCst) { Err(io::Error::from_raw_os_error(1167)) } else { Ok(()) }
    }
}

struct Lock(Arc<InMemory>);

impl Drop for Lock {
    fn drop(&mut self) {
        self.0.is_let_go.store(true, Ordering::SeqCst);
    }
}

impl PartIo for Lock {
    fn read(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.0.is_there()?;
        buffer.copy_from_slice(&self.0.parts[index].lock().unwrap()[offset as usize..][..buffer.len()]);
        Ok(())
    }

    fn write(&self, index: usize, offset: u64, buffer: &[u8]) -> io::Result<()> {
        self.0.is_there()?;
        self.0.parts[index].lock().unwrap()[offset as usize..][..buffer.len()].copy_from_slice(buffer);
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        self.0.is_there()?;
        self.0.flushes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A GUID as a GPT stores it, with its first three numbers turned around.
fn as_on_disk(guid: u128) -> [u8; 16] {
    let mut bytes = guid.to_be_bytes();
    bytes[..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    bytes
}

fn around(drive: &Arc<InMemory>, block: u32) -> Partitions {
    around_with(drive, block, GAP)
}

fn around_with(drive: &Arc<InMemory>, block: u32, gap: usize) -> Partitions {
    let lengths = drive.parts.each_ref().map(|part| part.lock().unwrap().len());
    let starts = [FIRST, FIRST + lengths[0] + gap];
    // An EFI partition and one for Linux.
    let types = [0xc12a_7328_f81f_11d2_ba4b_00a0_c93e_c93b, 0x0fc6_3daf_8483_4772_8e79_3d69_d847_7de4];
    let partition = |index: usize| Partition {
        start: starts[index] as u64 / u64::from(block),
        blocks: lengths[index] as u64 / u64::from(block),
        type_guid: as_on_disk(types[index]),
        guid: [index as u8 + 1; 16],
        attributes: 0,
        name: String::new(),
    };
    let layout = Layout::new(block, [7; 16], vec![partition(0), partition(1)]).unwrap();
    Partitions::around(layout, Lock(Arc::clone(drive)))
}

/// The disk as the VMM opens it, from its own reading of what it's told.
fn opened((handles, words): ForVmm) -> Arc<dyn BlockBackend> {
    // They are the VMM's from here on.
    for handle in handles {
        let _ = handle.into_raw_handle();
    }
    let kernel = ["--kernel", "k", "--no-net", "1"].map(str::to_owned);
    let Ok(CliParseOutcome::Run(config)) = MachineConfig::parse_args(kernel.into_iter().chain(words)) else {
        panic!("the VMM doesn't take the words")
    };
    assert_eq!(config.disks[0].controller, Some(guesthouse_vmm::DiskController::Nvme));
    let serial = config.disks[0].serial.clone().unwrap();
    let disk = open_machine_disk(&config, &config.disks[0], serial).unwrap();
    // Never closed, as a VMM takes each number once and Windows would give them to the next test here.
    std::mem::forget(Arc::clone(&disk));
    disk
}

fn read(disk: &dyn BlockBackend, offset: usize, length: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0xee; length];
    // SAFETY: the buffer is there until this returns.
    unsafe { disk.readv(offset as u64, &mut [(bytes.as_mut_ptr(), length)]) }.map(|()| bytes)
}

fn write(disk: &dyn BlockBackend, offset: usize, bytes: &[u8]) -> io::Result<()> {
    // SAFETY: as above, and nothing writes to these.
    unsafe { disk.writev(offset as u64, &[(bytes.as_ptr().cast_mut(), bytes.len())]) }
}

#[test]
fn the_vmm_reads_and_writes_the_partitions_in_the_drives_own_blocks() {
    for block in [512u32, 4096] {
        let (drive, watched) = (InMemory::new(), Watched::default());
        let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&watched.kept);
        let partitions = around(&drive, block);
        let (_serving, for_vmm) = partitions.serve(&sink).unwrap();
        let disk = opened(for_vmm);
        let one = block as usize;
        assert_eq!((disk.logical_block_size(), disk.physical_block_size()), (block, 4096));
        assert_eq!(&read(&*disk, one, one).unwrap()[..8], b"EFI PART");
        assert_eq!(read(&*disk, FIRST, one).unwrap(), vec![0x11; one]);
        write(&*disk, FIRST + one, &vec![0x22; one]).unwrap();
        disk.flush().unwrap();
        assert_eq!(drive.flushes.load(Ordering::SeqCst), 1);
        // The table, and what is between the partitions, also where a write begins in one.
        for outside in [0, one, FIRST - one, FIRST + MIB - one, FIRST + MIB] {
            let refused = write(&*disk, outside, &vec![0x33; 2 * one]).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "at {outside}");
        }
        let now = drive.parts[0].lock().unwrap().clone();
        assert!(now[..one] == vec![0x11; one] && now[one..2 * one] == vec![0x22; one]);
        assert!(now[2 * one..].iter().all(|&byte| byte == 0x11));
        assert_eq!(watched.log(), []);
    }
}

#[test]
fn one_write_across_two_partitions_that_touch_goes_to_both() {
    for block in [512, 4096] {
        let (drive, watched) = (InMemory::new(), Watched::default());
        let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&watched.kept);
        let partitions = around_with(&drive, block, 0);
        let (_serving, for_vmm) = partitions.serve(&sink).unwrap();
        let disk = opened(for_vmm);
        let one = block as usize;
        let written = [vec![0x22; one], vec![0x33; one]].concat();
        write(&*disk, FIRST + MIB - one, &written).unwrap();
        assert_eq!(read(&*disk, FIRST + MIB - one, 2 * one).unwrap(), written);
        let [first, second] = drive.parts.each_ref().map(|part| part.lock().unwrap().clone());
        assert!(first[..MIB - one].iter().all(|&byte| byte == 0x11) && first[MIB - one..] == written[..one]);
        assert!(second[..one] == written[one..] && second[one..] == guest::disk()[one..]);
    }
}

#[test]
fn a_drive_that_goes_away_fails_each_time_and_is_told_once() {
    let (drive, watched) = (InMemory::new(), Watched::default());
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&watched.kept);
    let partitions = around(&drive, 512);
    let (_serving, for_vmm) = partitions.serve(&sink).unwrap();
    let disk = opened(for_vmm);
    drive.is_gone.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        assert!(read(&*disk, FIRST, 512).is_err());
        assert!(write(&*disk, FIRST, &[0; 512]).is_err());
        assert!(disk.flush().is_err());
    }
    let told = watched.log();
    let [Event::Problem(told)] = &told[..] else { panic!("{told:?}") };
    assert!(told.contains("drive with the machine's partitions failed"), "{told}");
}

/// Also where something still has an end of its pipes, as a VMM would that didn't end.
#[test]
fn a_vmm_that_is_over_gets_nothing_more_and_the_partitions_are_let_go() {
    let (drive, watched) = (InMemory::new(), Watched::default());
    let sink: Arc<dyn Sink> = Arc::<Kept>::clone(&watched.kept);
    let partitions = around(&drive, 512);
    let (serving, for_vmm) = partitions.serve(&sink).unwrap();
    let earlier = opened(for_vmm);
    write(&*earlier, FIRST, &[0x22; 512]).unwrap();
    drop(serving);
    assert!(write(&*earlier, FIRST, &[0x33; 512]).is_err());
    // The next one, after a restart, finds what the first wrote.
    let (serving, for_vmm) = partitions.serve(&sink).unwrap();
    let later = opened(for_vmm);
    assert_eq!(read(&*later, FIRST, 512).unwrap(), [0x22; 512]);
    assert!(write(&*earlier, FIRST, &[0x33; 512]).is_err());
    assert_eq!(read(&*later, FIRST, 512).unwrap(), [0x22; 512]);
    drop(serving);
    assert!(!drive.is_let_go.load(Ordering::SeqCst));
    drop(partitions);
    assert!(drive.is_let_go.load(Ordering::SeqCst));
}

#[test]
fn each_start_of_the_vmm_is_given_the_disk_anew() {
    let folder = Folder::new("partitions-restart");
    let (drive, watched) = (InMemory::new(), Watched::default());
    let mark = folder.path("mark").display().to_string();
    let says = says_its_words(&folder);
    let script = format!("{says}\r\nif exist {mark} (exit 0) else (echo x>{mark}& exit {RESTARTS})");
    let ready = Ready { partitions: Some(around(&drive, 512)), ..folder.stand_in(&script) };
    watched.run(&ready).unwrap();
    let starts = watched.starts();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(starts.iter().all(|words| words.matches("--disk-spec").count() == 1), "{starts:?}");
    // They stay locked while the guest restarts, and until its start is over.
    assert!(!drive.is_let_go.load(Ordering::SeqCst));
    drop(ready);
    assert!(drive.is_let_go.load(Ordering::SeqCst));
}

fn from_a_drive(settings: BootSettings) -> BootSettings {
    // Never looked for: only the start's `boot` locks it.
    BootSettings { drive: Some(DriveChoice::numbered(9999, &[1, 2])), ..settings }
}

#[test]
fn a_machine_from_a_drive_keeps_variables_of_its_own_whoever_ran_it() {
    let folder = Folder::new("partitions-variables");
    let running = Running::with(kept::parts(&folder));
    let disk = folder.path("m.vhdx");
    let settings = from_a_drive(BootSettings {
        gpu: GpuChoice::None,
        vmm_backend: VmmBackend::Native,
        ..BootSettings::new("guesthouse-test-drive", disk.clone())
    });
    // As its start on Hyper-V leaves it.
    fs::write(of_hyper_v(&disk), "Hyper-V's").unwrap();
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
    let first = ready(&settings, &HeldShares::default(), &running).unwrap();
    assert_eq!((&first.to_set_up, first.partitions.is_none()), (&None, true));
    assert!(!first.line.iter().any(|word| word == "--disk-spec"), "{:?}", first.line);
    drop(first);
    assert_eq!(fs::read(variables(&disk)).unwrap(), b"no keys");
    fs::write(variables(&disk), "written").unwrap();
    drop(ready(&settings, &HeldShares::default(), &running).unwrap());
    assert_eq!(fs::read(variables(&disk)).unwrap(), b"written");
    assert_eq!(fs::read(of_hyper_v(&disk)).unwrap(), b"Hyper-V's");
    assert!(!disk.exists());
}

/// The firmware finds the EFI partition on the made disk and starts what is on it, as it does with an installed system.
/// `GUESTHOUSE_TEST_FIRMWARE` names the folder that `windows/firmware/build.ps1` wrote. Without it this is skipped.
#[test]
fn the_firmware_starts_the_system_on_the_efi_partition() {
    const GREETING: &str = "guesthouse: started from the EFI partition";
    let Some((vmm, _)) = vmm_and_kernel() else { return };
    let Some(firmware) = std::env::var_os("GUESTHOUSE_TEST_FIRMWARE").map(PathBuf::from) else {
        skipped("GUESTHOUSE_TEST_FIRMWARE doesn't name a built firmware");
        return;
    };
    for block in [512, 4096] {
        let folder = Folder::new(&format!("partitions-firmware-{block}"));
        let installed = folder.path("installed");
        fs::create_dir_all(installed.join(FIRMWARE)).unwrap();
        for name in ["OVMF_CODE.fd", "OVMF_VARS.fd", "OVMF_VARS.secboot.fd"] {
            let to = installed.join(FIRMWARE).join(name);
            fs::copy(firmware.join(name), &to).unwrap();
            for_every_container(&to);
        }
        let mut program = efi::EfiProgram::new();
        let off = program.put(&[1]);
        program.say(&format!("\r\n{GREETING}\r\n"));
        program.reset_until(off, 1);
        let mut system = efi::fat_in(block as usize, &[(efi::PROGRAM, &program.file())]);
        system.resize(system.len().next_multiple_of(MIB), 0);

        let parts = Parts { vmm: vmm.clone(), sound_helper: None, ..Parts::in_folder(&installed) };
        let settings = from_a_drive(real_settings(&folder));
        let mut ready = ready(&settings, &HeldShares::default(), &Running::with(parts)).unwrap();
        let (drive, watched) = (InMemory::holding([system.clone(), guest::disk()]), Watched::default());
        ready.partitions = Some(around(&drive, block));
        run_for_a_while(&watched, &ready, || ());
        let said = watched.log();
        assert!(
            said.iter().any(|event| matches!(event, Event::Guest(line) if line.contains(GREETING))),
            "{said:?}"
        );
        assert!(
            *drive.parts[0].lock().unwrap() == system && *drive.parts[1].lock().unwrap() == guest::disk()
        );
        // Its firmware keeps what it finds in the machine's own variables.
        assert_ne!(
            fs::read(variables(&settings.disk)).unwrap(),
            fs::read(firmware.join("OVMF_VARS.fd")).unwrap()
        );
    }
}

/// The VMM in its jail, with a Linux guest that reads and writes the second partition.
#[test]
fn the_real_vmm_runs_a_guest_on_partitions_to_its_end() {
    for block in [512, 4096] {
        let folder = Folder::new(&format!("partitions-real-{block}"));
        let program = guest::reads_and_writes_to("/dev/nvme0n1p2");
        let settings = from_a_drive(real_settings(&folder));
        let Some(mut ready) = real_with(&folder, program, settings, None, None) else { return };
        let (drive, watched) = (InMemory::new(), Watched::default());
        ready.partitions = Some(around(&drive, block));
        run_for_a_while(&watched, &ready, || ());
        assert!(watched.said(&Event::Guest(guest::ON_THE_DISK.trim_end().into())), "{:?}", watched.log());
        let after = drive.parts[1].lock().unwrap().clone();
        assert!(after[guest::WRITES_AT..].starts_with(guest::WRITTEN.as_bytes()));
        assert!(*drive.parts[0].lock().unwrap() == vec![0x11; MIB]);
        assert!(drive.flushes.load(Ordering::SeqCst) > 0);
    }
}
