use super::*;
use std::cell::RefCell;

fn chosen() -> Says {
    Says { serial: "S1".into(), guid: [7; 16], offset: 1 << 20, length: 1 << 30 }
}

/// Stands in for an open partition.
#[derive(Debug)]
struct Fake(Says);

impl Opened for Fake {
    fn says(&self) -> Result<Says> {
        Ok(self.0.clone())
    }
}

/// Opens what `now` says each time in turn, and keeps which access it was opened with.
fn opened(now: [Says; 2]) -> (Result<Fake>, Vec<u32>) {
    let asked = RefCell::new(Vec::new());
    let partition = open_expected(&chosen(), GENERIC_READ | GENERIC_WRITE, |access| {
        asked.borrow_mut().push(access);
        Ok(Fake(now[asked.borrow().len() - 1].clone()))
    });
    (partition, asked.into_inner())
}

#[test]
fn the_chosen_partition_is_opened_to_write_once_it_has_said_that_it_is() {
    let (partition, asked) = opened([chosen(), chosen()]);
    assert_eq!(partition.unwrap().0, chosen());
    assert_eq!(asked, [0, GENERIC_READ | GENERIC_WRITE]);
}

#[test]
fn another_partition_under_its_numbers_is_never_opened_to_write() {
    for other in [
        Says { serial: "S2".into(), ..chosen() },
        Says { guid: [8; 16], ..chosen() },
        Says { offset: 2 << 20, ..chosen() },
        Says { length: 2 << 30, ..chosen() },
    ] {
        let (partition, asked) = opened([other.clone(), chosen()]);
        assert!(partition.unwrap_err().to_string().contains("isn't the one that was chosen"));
        assert_eq!(asked, [0]);
        // One that comes there after it was asked is opened, and nothing is done with it.
        let (partition, asked) = opened([chosen(), other]);
        partition.unwrap_err();
        assert_eq!(asked.len(), 2);
    }
}

/// The partitions are asked with no right to read or write them, and say what their drive says of them.
#[test]
fn the_hosts_own_partitions_say_through_their_own_handle_what_their_drive_says() {
    let drives: Vec<Drive> = (0..32).filter_map(|number| drive(number).ok()).collect();
    for drive in &drives {
        assert_ne!(drive.guid, [0; 16], "drive {}", drive.number);
        for partition in &drive.partitions {
            // Not every one can be opened by everybody, or has a volume.
            let Ok(file) = open_file(&partition_path(drive, partition), 0, 0) else { continue };
            let expected = Says::of(drive, partition);
            assert_eq!(file.says().unwrap(), expected, "partition {} of {}", partition.number, drive.number);
        }
    }
}

/// A file that goes on past where the partition is said to end stands in for the drive.
#[test]
fn nothing_past_a_partitions_end_is_read_or_written() {
    const LENGTH: u64 = 4096;
    let path = std::env::temp_dir().join(format!("gh-hcs-locked-{}", std::process::id()));
    std::fs::write(&path, [7; 2 * LENGTH as usize]).unwrap();
    let file = File::options().read(true).write(true).open(&path).unwrap();
    let locked = Locked { file, length: LENGTH };
    let past = |tried: std::io::Result<()>| tried.unwrap_err().kind() == std::io::ErrorKind::InvalidInput;
    let mut buffer = [0; 1024];
    // Across the end, right behind it, and so far that the sum has no room in 64 bits.
    for offset in [LENGTH - 512, LENGTH, LENGTH + 512, u64::MAX - 511, u64::MAX] {
        assert!(past(locked.write_at(offset, &[9; 1024])), "{offset}");
        assert!(past(locked.read_at(offset, &mut buffer)), "{offset}");
    }
    assert_eq!(buffer, [0; 1024]);
    assert!(std::fs::read(&path).unwrap() == [7; 2 * LENGTH as usize]);
    // Up to the end it's the partition's.
    locked.write_at(LENGTH - 1024, &[9; 1024]).unwrap();
    locked.read_at(LENGTH - 1024, &mut buffer).unwrap();
    assert_eq!(buffer, [9; 1024]);
    drop(locked);
    let now = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let (before, after) = now.split_at(LENGTH as usize);
    assert!(before[..3072] == [7; 3072] && before[3072..] == [9; 1024] && after == [7; LENGTH as usize]);
}

#[test]
fn a_partition_is_opened_to_read_with_no_right_to_write_it() {
    let asked = RefCell::new(Vec::new());
    let open = |access| {
        asked.borrow_mut().push(access);
        Ok(Fake(chosen()))
    };
    open_expected(&chosen(), GENERIC_READ, open).unwrap();
    assert_eq!(asked.into_inner(), [0, GENERIC_READ]);
}

/// The volume Windows runs from can be listed by everybody, so its files stand in for a chosen one's.
#[test]
fn a_volumes_files_are_only_opened_for_the_partition_that_was_read() {
    let system = std::path::Path::new(r"C:\");
    let of_system = |drive: &Drive, partition: &DrivePartition| {
        crate::disk::partition_mount_points(drive.number, partition.number).iter().any(|at| at == system)
    };
    let drives = (0..32).filter_map(|number| drive(number).ok());
    let found = drives.flat_map(|drive| {
        drive.partitions.clone().into_iter().map(move |partition| (drive.clone(), partition))
    });
    // A PC whose system's drive has no GPT has none to look at.
    let Some((drive, partition)) = found.into_iter().find(|(drive, partition)| of_system(drive, partition))
    else {
        return;
    };
    assert!(volume(&drive, &partition).unwrap().read_dir("").unwrap().len() > 1);
    let other = Drive { serial: "another".into(), ..drive.clone() };
    let moved = DrivePartition { offset: partition.offset + 512, ..partition.clone() };
    let anew = DrivePartition { guid: [8; 16], ..partition.clone() };
    for (drive, partition) in [(&other, &partition), (&drive, &moved), (&drive, &anew)] {
        let said = volume(drive, partition).err().unwrap().to_string();
        assert!(said.contains("isn't the one that was chosen"), "{said}");
    }
}
