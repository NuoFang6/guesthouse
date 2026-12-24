use super::*;
use serde_json::json;

fn part(number: u32, guid: &str, start: u64, size: u64) -> HostPartition {
    HostPartition { number, guid: guid.into(), start, size, ..Default::default() }
}

fn drive(number: u32, name: &str) -> HostDrive {
    HostDrive {
        number,
        name: name.into(),
        size: 2_000_398_934_016,
        serial: format!("serial of {name}"),
        guid: format!("table of {name}"),
        partitions: vec![
            part(1, &format!("efi of {name}"), 1 << 20, 1 << 30),
            part(2, &format!("root of {name}"), 2 << 30, 500 << 30),
            part(3, &format!("data of {name}"), 600 << 30, 900 << 30),
        ],
        windows: false,
    }
}

fn numbered(number: u32, drive: HostDrive) -> HostDrive {
    HostDrive { number, ..drive }
}

fn chosen() -> DriveSource {
    drive(1, "Arch SSD").source(&[1, 2]).unwrap()
}

#[test]
fn the_drive_is_found_by_what_it_is_under_whatever_number() {
    let own = drive(1, "Arch SSD");
    assert_eq!(chosen().here(&[drive(0, "Windows SSD"), own.clone()]), Ok(chosen()));
    // Another drive of the same model and with the same partitions has its number now.
    let moved = [drive(1, "Other SSD"), numbered(4, own.clone())];
    let here = chosen().here(&moved).unwrap();
    assert_eq!((here.drive, here.partitions.clone()), (4, vec![1, 2]));
    assert_eq!(here.identity, chosen().identity);
    // Its partitions are numbered anew too.
    let mut renumbered = own;
    renumbered.partitions.remove(2);
    renumbered.partitions[0].number = 5;
    assert_eq!(chosen().here(&[renumbered]).unwrap().partitions, [5, 2]);
}

/// Each by itself is enough, and the words say which drive was meant and which is there.
#[test]
fn a_drive_that_differs_in_one_thing_is_not_taken() {
    let changed = |change: &dyn Fn(&mut HostDrive)| {
        let mut other = drive(1, "Arch SSD");
        change(&mut other);
        chosen().here(&[drive(0, "Windows SSD"), other]).unwrap_err()
    };
    for (said, why) in [
        (changed(&|other| other.serial = "x".into()), "it has another serial number"),
        (changed(&|other| other.guid = "x".into()), "its partition table is another one"),
        (changed(&|other| other.size += 512), "it has another size"),
        (changed(&|other| other.partitions[1].guid = "x".into()), "partition 2 isn't on it"),
        (changed(&|other| other.partitions[1].start += 512), "partition 2 has another place or size on it"),
        (changed(&|other| other.partitions[0].size -= 512), "partition 1 has another place or size on it"),
        (
            changed(&|other| other.partitions[2].guid = "root of Arch SSD".into()),
            "two partitions on it say that they are partition 2",
        ),
    ] {
        assert!(said.contains(&format!("Drive 1 is Arch SSD (2.0 TB) now: {why}. ")), "{said}");
        assert!(
            said.starts_with("It starts from partitions 1, 2 of Arch SSD (2.0 TB), which isn't"),
            "{said}"
        );
        assert!(!said.contains("serial of"), "a serial number isn't for the words: {said}");
    }
    let other = chosen().here(&[drive(0, "Windows SSD"), drive(1, "Other SSD")]).unwrap_err();
    assert!(
        other.contains("Drive 1 is Other SSD (2.0 TB) now: its partition table is another one, "),
        "{other}"
    );
    assert!(chosen().here(&[drive(0, "Windows SSD")]).unwrap_err().contains("no drive 1 with a GPT now."));
}

#[test]
fn of_two_drives_that_are_the_same_in_everything_none_is_taken() {
    let own = drive(1, "Arch SSD");
    let said = chosen().here(&[own.clone(), numbered(2, own.clone())]).unwrap_err();
    assert!(said.starts_with("Drives 1 and 2 both say"), "{said}");
    // A copy on another drive has all but the serial number.
    let copy = HostDrive { serial: "x".into(), ..numbered(2, own.clone()) };
    assert_eq!(chosen().here(&[copy, own]).unwrap().drive, 1);
}

#[test]
fn a_number_alone_starts_nothing() {
    let old: DriveSource = serde_json::from_value(json!({"drive": 1, "partitions": [1, 2]})).unwrap();
    assert_eq!(old, DriveSource::numbered(1, &[1, 2]));
    let said = old.here(&[drive(1, "Other SSD")]).unwrap_err();
    assert!(said.contains("Drive 1 is Other SSD (2.0 TB) now. Confirm the drive in the app"), "{said}");
    // Nor one that says of its drive or partitions nothing that could fit.
    let nameless = HostDrive { guid: String::new(), ..drive(1, "Arch SSD") };
    assert!(nameless.source(&[1]).unwrap().here(std::slice::from_ref(&nameless)).is_err());
    assert!(DriveSource { partitions: vec![1], ..chosen() }.here(&[drive(1, "Arch SSD")]).is_err());
    assert!(drive(1, "Arch SSD").source(&[]).unwrap().here(&[drive(1, "Arch SSD")]).is_err());
}

#[test]
fn what_is_confirmed_is_the_same_drive_if_its_there_and_else_the_one_with_its_number() {
    let drives = [drive(1, "Other SSD"), drive(4, "Arch SSD")];
    let old = DriveSource::numbered(1, &[1, 2]);
    assert_eq!(old.to_confirm(&drives), drives[0].source(&[1, 2]));
    assert_eq!(old.to_confirm(&drives[1..]), None);
    // A partition that was made larger is confirmed as it is now.
    let mut grown = drives.clone();
    grown[1].partitions[1].size += 1 << 30;
    let asked = chosen().to_confirm(&grown).unwrap();
    assert_eq!(asked, grown[1].source(&[1, 2]).unwrap());
    assert!(chosen().here(&grown).is_err());
    assert_eq!(asked.here(&grown), Ok(asked.clone()));
    assert_eq!(DriveSource::numbered(4, &[9]).to_confirm(&drives), None);
}

#[test]
fn a_choice_is_cut_down_and_compared_by_its_partitions() {
    let root = chosen().only(&[2]);
    assert_eq!(root, drive(1, "Arch SSD").source(&[2]).unwrap());
    assert!(root.overlaps(&chosen()) && chosen().overlaps(&root));
    let efi = chosen().only(&[1]);
    assert!(!root.overlaps(&efi));
    // The same partition under another number, and another drive's under the same one.
    assert!(root.overlaps(&numbered(7, drive(1, "Arch SSD")).source(&[2]).unwrap()));
    assert!(!root.overlaps(&drive(1, "Other SSD").source(&[2]).unwrap()));
    assert!(root.overlaps(&DriveSource::numbered(1, &[2, 3])));
    assert!(!root.overlaps(&DriveSource::numbered(2, &[2])));
    // Moved and grown it's the same system's, and a drive's number says nothing of that.
    let mut grown = numbered(7, drive(1, "Arch SSD"));
    grown.partitions[1].size += 512;
    assert!(root.same_partitions(&grown.source(&[2]).unwrap()));
    assert!(!root.same_partitions(&chosen()) && !root.same_partitions(&efi));
    assert!(!root.same_partitions(&drive(1, "Other SSD").source(&[2]).unwrap()));
    let copy = HostDrive { serial: "x".into(), ..drive(1, "Arch SSD") };
    assert!(!root.same_partitions(&copy.source(&[2]).unwrap()));
    let anew = HostDrive { guid: "x".into(), ..drive(1, "Arch SSD") };
    assert!(!root.same_partitions(&anew.source(&[2]).unwrap()));
    assert!(!DriveSource::numbered(1, &[2]).same_partitions(&DriveSource::numbered(1, &[2])));
    assert_eq!(root.words(), "partition 2 of Arch SSD (2.0 TB)");
}
