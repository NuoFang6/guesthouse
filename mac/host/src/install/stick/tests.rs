// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;

fn folder(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("gh-stick-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn the_drivers_stick_is_64_mb_unless_its_files_need_more() {
    let folder = folder("size");
    let small = folder.join("small");
    fs::write(&small, vec![0u8; 1000]).unwrap();
    assert_eq!(megabytes(std::slice::from_ref(&small)), 64);
    let big = folder.join("big");
    File::create(&big).unwrap().set_len(100_000_000).unwrap();
    assert_eq!(megabytes(&[small, big]), 126);
    let _ = fs::remove_dir_all(folder);
}

/// A real stick: made, mounted again, and read back, with its label and file system as the guest
/// finds them.
#[test]
fn a_real_stick_holds_the_files_under_the_label_the_guest_looks_for() {
    let folder = folder("real");
    let (first, second) = (folder.join("install.ps1"), folder.join("driver.sys"));
    fs::write(&first, "write-host hello\n").unwrap();
    fs::write(&second, vec![7u8; 300_000]).unwrap();
    let image = folder.join("stick.img");
    make(&image, &[first.clone(), second.clone()]).unwrap();
    assert_eq!(fs::metadata(&image).unwrap().len(), 64 * 1_048_576);
    let mut mbr = [0u8; 512];
    File::open(&image).unwrap().read_exact(&mut mbr).unwrap();
    assert_eq!(&mbr[510..512], &[0x55, 0xaa]);
    assert_eq!(u32::from_le_bytes([mbr[440], mbr[441], mbr[442], mbr[443]]), MBR_DISK_SIGNATURE);
    assert_eq!(mbr[450], MBR_FAT16B_TYPE);
    assert_eq!(u32::from_le_bytes([mbr[454], mbr[455], mbr[456], mbr[457]]), MBR_PART_START_LBA);

    let mount = folder.join("mount");
    fs::create_dir_all(&mount).unwrap();
    run(
        Command::new(HDIUTIL)
            .args([
                "attach",
                "-quiet",
                "-nobrowse",
                "-readonly",
                "-imagekey",
                "diskimage-class=CRawDiskImage",
            ])
            .arg("-mountpoint")
            .arg(&mount)
            .arg(&image),
        "mount it to read it",
    )
    .unwrap();
    let said = run(Command::new("/usr/sbin/diskutil").arg("info").arg(&mount), "ask for its information");
    let first_back = fs::read_to_string(mount.join("install.ps1"));
    let second_back = fs::read(mount.join("driver.sys"));
    detach(&mount.to_string_lossy()).unwrap();

    let said = said.unwrap();
    assert!(said.contains("Volume Name:") && said.contains(LABEL), "{said}");
    assert!(said.contains("FAT16"), "{said}");
    assert_eq!(first_back.unwrap(), "write-host hello\n");
    assert_eq!(second_back.unwrap(), fs::read(second).unwrap());

    // Direct read without mounting reads an 8.3 file and stops at the first NUL byte.
    let status = folder.join("GHSTAT.TXT");
    let mut padded = vec![0u8; 4096];
    let msg = b"guesthouse: system installed\nguesthouse: driver installed\n";
    padded[..msg.len()].copy_from_slice(msg);
    fs::write(&status, &padded).unwrap();
    make(&image, &[first, status]).unwrap();
    assert_eq!(read_text(&image, "GHSTAT.TXT").as_deref(), Some(std::str::from_utf8(msg).unwrap()));
    assert_eq!(read_text(&image, "MISSING.TXT"), None);
    let _ = fs::remove_dir_all(folder);
}

#[test]
fn read_text_reads_legacy_unpartitioned_superfloppy() {
    let folder = folder("superfloppy");
    let image = folder.join("legacy.img");
    File::create(&image).unwrap().set_len(64 * 1_048_576).unwrap();
    let attached = run(
        Command::new(HDIUTIL)
            .args(["attach", "-nomount", "-imagekey", "diskimage-class=CRawDiskImage"])
            .arg(&image),
        "attach legacy image",
    )
    .unwrap();
    let dev = attached.split_whitespace().next().unwrap().to_owned();
    let formatted = run(Command::new(NEWFS_MSDOS).args(["-F", "16", "-v", LABEL]).arg(&dev), "format legacy");
    detach(&dev).unwrap();
    formatted.unwrap();

    let status = folder.join("GHSTAT.TXT");
    let msg = b"guesthouse: legacy ok\n";
    fs::write(&status, msg).unwrap();
    copy_in(&image, &[status]).unwrap();
    assert_eq!(read_text(&image, "GHSTAT.TXT").as_deref(), Some("guesthouse: legacy ok\n"));
    let _ = fs::remove_dir_all(folder);
}

#[test]
fn a_stick_that_cannot_be_made_leaves_no_image_and_says_why() {
    let folder = folder("fails");
    let image = folder.join("stick.img");
    let missing = folder.join("not-there");
    let said = make(&image, &[missing]).unwrap_err();
    assert!(said.contains("not-there"), "{said}");
    assert!(!image.exists());
    let _ = fs::remove_dir_all(folder);
}
