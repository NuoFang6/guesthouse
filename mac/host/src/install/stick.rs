// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The driver's disk: a small raw disk image with an MBR partition table and one FAT16 volume
//! labelled `RUXN`, which holds the driver's files. The Mac presents it to Linux as a virtio-blk
//! disk with serial `stick` (see `ubuntu::DRIVER_RULES`) and to Windows as a USB stick.
//! Windows does not auto-mount an unpartitioned FAT16 superfloppy on a fixed NVMe
//! controller, so the volume lives inside a standard 1 MiB-aligned MBR partition. The guest finds it
//! by that label, so the label, the file system and the files at the top of the volume are what the
//! guest reads.
//!
//! It is made with the system's own tools, as the answer disc is: `hdiutil` attaches the image
//! without mounting it, `newfs_msdos` makes the volume, and `hdiutil` mounts it in a folder of its
//! own to copy the files in. No script is run.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

/// The volume's label, which the guest looks the stick up by.
pub const LABEL: &str = crate::install::windows::STICK_LABEL;
/// The driver's disk, at least, and the room it keeps beside its files.
const MEGABYTES: u64 = 64;
const SPARE_MEGABYTES: u64 = 16;
/// Detaching can be refused for a moment after the last write, so it is tried again.
const DETACH_TRIES: u32 = 5;
const DETACH_WAIT: Duration = Duration::from_millis(400);
const SECTOR_BYTES: u64 = 512;
/// 1 MiB-aligned start sector for partition 1 (required so Windows auto-mounts fixed NVMe sticks).
const MBR_PART_START_LBA: u32 = 2048;
/// Non-zero deterministic MBR disk signature (`"RUXN"` little-endian).
const MBR_DISK_SIGNATURE: u32 = 0x4e58_5552;
/// MBR partition type for FAT16B (> 32 MiB, LBA-addressed).
const MBR_FAT16B_TYPE: u8 = 0x06;
const HDIUTIL: &str = "/usr/bin/hdiutil";
const NEWFS_MSDOS: &str = "/sbin/newfs_msdos";

/// A stick that holds `files`: 64 MB, or more when they need it (a Linux package's `.deb`s).
pub fn megabytes(files: &[PathBuf]) -> u64 {
    let bytes: u64 = files.iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum();
    // FAT's own tables and the clusters' rounding take about a tenth more.
    let needed = bytes / 1_000_000 * 11 / 10 + SPARE_MEGABYTES;
    needed.max(MEGABYTES)
}

/// Makes `image` a stick with `files` at the top of its volume.
pub fn make(image: &Path, files: &[PathBuf]) -> Result<(), String> {
    let _ = fs::remove_file(image);
    let result = format(image, megabytes(files)).and_then(|()| copy_in(image, files));
    if result.is_err() {
        let _ = fs::remove_file(image);
    }
    result
}

/// An image of zeros with an MBR partition table and one FAT16 volume.
fn format(image: &Path, megabytes: u64) -> Result<(), String> {
    let total_bytes = megabytes * 1_048_576;
    let total_sectors = u32::try_from(total_bytes / SECTOR_BYTES)
        .map_err(|_| "The driver's disk is too large for an MBR partition table.".to_owned())?;
    let part_sectors = total_sectors
        .checked_sub(MBR_PART_START_LBA)
        .filter(|&s| s > 0)
        .ok_or_else(|| "The driver's disk is too small for an MBR partition table.".to_owned())?;
    let mut mbr = [0u8; 512];
    mbr[440..444].copy_from_slice(&MBR_DISK_SIGNATURE.to_le_bytes());
    mbr[446] = 0x00;
    mbr[447..450].copy_from_slice(&[0xfe, 0xff, 0xff]);
    mbr[450] = MBR_FAT16B_TYPE;
    mbr[451..454].copy_from_slice(&[0xfe, 0xff, 0xff]);
    mbr[454..458].copy_from_slice(&MBR_PART_START_LBA.to_le_bytes());
    mbr[458..462].copy_from_slice(&part_sectors.to_le_bytes());
    mbr[510..512].copy_from_slice(&[0x55, 0xaa]);

    let mut file = File::create(image).map_err(|e| format!("The driver's disk could not be made: {e}"))?;
    file.set_len(total_bytes).map_err(|e| format!("The driver's disk could not be made: {e}"))?;
    file.write_all(&mbr)
        .map_err(|e| format!("The driver's disk's partition table could not be written: {e}"))?;
    drop(file);

    let attached = run(
        crate::environment::Child::Tool
            .command(HDIUTIL)
            .args(["attach", "-nomount", "-imagekey", "diskimage-class=CRawDiskImage"])
            .arg(image),
        "attach the driver's disk",
    )?;
    // The first word of the first line is the disk's device (e.g. /dev/disk5); partition 1 is /dev/disk5s1.
    let device = attached
        .split_whitespace()
        .next()
        .filter(|word| word.starts_with("/dev/"))
        .ok_or("hdiutil did not name the driver's disk.")?
        .to_owned();
    let part_prefix = format!("{device}s");
    let part_device = attached
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .find(|word| word.starts_with(&part_prefix))
        .map_or_else(|| format!("{device}s1"), str::to_owned);
    let made = run(
        crate::environment::Child::Tool
            .command(NEWFS_MSDOS)
            .args(["-F", "16", "-v", LABEL])
            .arg(&part_device),
        "make the driver's disk's volume",
    );
    let detached = detach(&device);
    made.and(detached)
}

/// Mounts the volume in a folder of its own, copies the files into it and lets it go.
fn copy_in(image: &Path, files: &[PathBuf]) -> Result<(), String> {
    // One folder for each stick, as the agent can make two at once (two installs).
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mount = std::env::temp_dir().join(format!(
        "guesthouse-stick-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&mount);
    fs::create_dir_all(&mount).map_err(|e| format!("Cannot make {}: {e}", mount.display()))?;
    let attached = run(
        crate::environment::Child::Tool
            .command(HDIUTIL)
            .args(["attach", "-quiet", "-nobrowse", "-imagekey", "diskimage-class=CRawDiskImage"])
            .arg("-mountpoint")
            .arg(&mount)
            .arg(image),
        "mount the driver's disk",
    );
    let copied = attached.and_then(|_| {
        files.iter().try_for_each(|file| {
            let name = file.file_name().ok_or_else(|| format!("{} has no name.", file.display()))?;
            // Read and write raw bytes rather than `fs::copy`, which uses `copyfile` on macOS and
            // creates `._*` AppleDouble files on FAT volumes for extended attributes.
            let bytes = fs::read(file)
                .map_err(|e| format!("{} could not be read for the driver's disk: {e}", file.display()))?;
            fs::write(mount.join(name), bytes)
                .map_err(|e| format!("{} could not be put on the driver's disk: {e}", file.display()))
        })
    });
    let detached = detach(&mount.to_string_lossy());
    let _ = fs::remove_dir(&mount);
    copied.and(detached)
}

fn detach(target: &str) -> Result<(), String> {
    let mut last = Ok(());
    for _ in 0..DETACH_TRIES {
        last = run(
            crate::environment::Child::Tool.command(HDIUTIL).args(["detach", "-quiet", target]),
            "let go of the driver's disk",
        )
        .map(|_| ());
        if last.is_ok() {
            return Ok(());
        }
        thread::sleep(DETACH_WAIT);
    }
    last
}

/// Runs a command and gives what it said, or a sentence with what it said when it failed.
fn run(command: &mut Command, what: &str) -> Result<String, String> {
    let output = command.output().map_err(|e| format!("Could not {what}: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(format!("Could not {what}: {}", String::from_utf8_lossy(&output.stderr).trim()))
}

/// Returns the byte offset of partition 1 when `sector0` holds a valid MBR FAT16 partition entry,
/// or `0` for legacy unpartitioned superfloppy images.
fn mbr_fat16_offset(sector0: &[u8; 512]) -> u64 {
    if sector0[510..512] != [0x55, 0xaa] {
        return 0;
    }
    let ptype = sector0[450];
    let lba_start = u32::from_le_bytes([sector0[454], sector0[455], sector0[456], sector0[457]]);
    let sectors = u32::from_le_bytes([sector0[458], sector0[459], sector0[460], sector0[461]]);
    if matches!(ptype, 0x04 | 0x06 | 0x0e) && lba_start > 0 && sectors > 0 {
        u64::from(lba_start) * SECTOR_BYTES
    } else {
        0
    }
}

/// Reads a root-directory 8.3 file directly from a raw FAT16 stick image (MBR-partitioned or
/// legacy superfloppy) without mounting it, so the host can inspect guest-written status while the
/// VM holds the image open. Returns the text up to the first NUL byte, or `None` when the image or
/// file is missing or not FAT16.
pub fn read_text(image: &Path, name: &str) -> Option<String> {
    let target = fat_name_8_3(name)?;
    let mut file = File::open(image).ok()?;
    let mut sector0 = [0u8; 512];
    file.read_exact(&mut sector0).ok()?;
    let part_off = mbr_fat16_offset(&sector0);
    let bpb = if part_off == 0 {
        sector0
    } else {
        let mut buf = [0u8; 512];
        file.seek(SeekFrom::Start(part_off)).ok()?;
        file.read_exact(&mut buf).ok()?;
        buf
    };
    let bps = u16::from_le_bytes([bpb[11], bpb[12]]) as u64;
    let spc = bpb[13] as u64;
    let reserved = u16::from_le_bytes([bpb[14], bpb[15]]) as u64;
    let fats = bpb[16] as u64;
    let root_entries = u16::from_le_bytes([bpb[17], bpb[18]]) as usize;
    let spf = u16::from_le_bytes([bpb[22], bpb[23]]) as u64;
    if bps < 512 || !bps.is_power_of_two() || spc == 0 || fats == 0 || spf == 0 || root_entries == 0 {
        return None;
    }

    let fat_off = part_off.checked_add(reserved.checked_mul(bps)?)?;
    let root_off = part_off.checked_add(reserved.checked_add(fats.checked_mul(spf)?)?.checked_mul(bps)?)?;
    let root_bytes = (root_entries as u64).checked_mul(32)?;
    let data_off = root_off.checked_add(root_bytes.div_ceil(bps).checked_mul(bps)?)?;
    let cluster_bytes = spc.checked_mul(bps)?;

    file.seek(SeekFrom::Start(root_off)).ok()?;
    let mut root = vec![0u8; root_bytes.min(1 << 20) as usize];
    file.read_exact(&mut root).ok()?;
    let entry = root
        .as_chunks::<32>()
        .0
        .iter()
        .find(|ent| ent[0] != 0x00 && ent[0] != 0xe5 && (ent[11] & 0x18) == 0 && ent[..11] == target)?;
    let mut cluster = u16::from_le_bytes([entry[26], entry[27]]);
    let size = u32::from_le_bytes([entry[28], entry[29], entry[30], entry[31]]) as usize;
    if size == 0 || cluster < 2 {
        return Some(String::new());
    }

    // Cap reads so a corrupt image cannot allocate unbounded memory.
    let want = size.min(64 * 1024);
    let mut fat = vec![0u8; (spf.checked_mul(bps)?).min(1 << 20) as usize];
    file.seek(SeekFrom::Start(fat_off)).ok()?;
    file.read_exact(&mut fat).ok()?;

    let mut out = Vec::with_capacity(want);
    let mut steps = 0usize;
    while out.len() < want && (2..0xfff8).contains(&cluster) && steps < 1024 {
        steps += 1;
        let off = data_off.checked_add((u64::from(cluster) - 2).checked_mul(cluster_bytes)?)?;
        let take = (want - out.len()).min(cluster_bytes as usize);
        let mut chunk = vec![0u8; take];
        file.seek(SeekFrom::Start(off)).ok()?;
        file.read_exact(&mut chunk).ok()?;
        out.extend_from_slice(&chunk);
        let next_idx = usize::from(cluster) * 2;
        if next_idx + 2 > fat.len() {
            break;
        }
        cluster = u16::from_le_bytes([fat[next_idx], fat[next_idx + 1]]);
    }
    let end = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    Some(String::from_utf8_lossy(&out[..end]).into_owned())
}

/// Converts an 8.3 ASCII filename (`GHSTAT.TXT`) into its 11-byte uppercase FAT directory name.
fn fat_name_8_3(name: &str) -> Option<[u8; 11]> {
    let (stem, ext) = name.split_once('.').unwrap_or((name, ""));
    if stem.is_empty() || stem.len() > 8 || ext.len() > 3 {
        return None;
    }
    let mut out = [b' '; 11];
    for (i, b) in stem.bytes().enumerate() {
        if !b.is_ascii_graphic() || b == b'.' {
            return None;
        }
        out[i] = b.to_ascii_uppercase();
    }
    for (i, b) in ext.bytes().enumerate() {
        if !b.is_ascii_graphic() || b == b'.' {
            return None;
        }
        out[8 + i] = b.to_ascii_uppercase();
    }
    Some(out)
}

#[cfg(test)]
mod tests;
