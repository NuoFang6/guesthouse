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
    let partition = open_expected(&chosen(), |access| {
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
            let path =
                format!(r"\\?\GLOBALROOT\Device\Harddisk{}\Partition{}", drive.number, partition.number);
            // Not every one can be opened by everybody, or has a volume.
            let Ok(handle) = open(&path, 0, 0) else { continue };
            // SAFETY: the handle was just opened, is valid, and is owned by the file from here on.
            let file = unsafe { File::from_raw_handle(handle as _) };
            let expected = Says {
                serial: drive.serial.clone(),
                guid: partition.guid,
                offset: partition.offset,
                length: partition.length,
            };
            assert_eq!(file.says().unwrap(), expected, "partition {} of {}", partition.number, drive.number);
        }
    }
}
