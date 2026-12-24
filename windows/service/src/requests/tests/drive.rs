//! Machines started from this PC's own partitions: only administrators, never a mounted partition,
//! and nothing done to them that needs a disk of their own.

use super::*;
use guesthouse_control::{DriveSource, HostDrive, HostPartition};
use guesthouse_host_windows::drive_setup::files;

struct Admin {
    answers: Sender<Answer>,
    administrator: bool,
}

impl Connection for Admin {
    fn send(&mut self, answer: &Answer) -> io::Result<()> {
        self.answers.send(answer.clone()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn gone(&mut self) -> bool {
        false
    }
    fn may_read(&mut self, path: &Path) -> Result<(PathBuf, Held), String> {
        Ok((path.to_owned(), Box::new(())))
    }
    fn may_share(&mut self, _: &Path, _: bool) -> Result<Held, String> {
        Ok(Box::new(()))
    }
    fn may_place(&mut self, _: &Path) -> Result<Held, String> {
        Ok(Box::new(()))
    }
    fn asker(&self) -> Asker {
        Asker { user: USER.into(), administrator: self.administrator }
    }
}

/// One drive like the owner's: an EFI and a Linux partition, and Windows' own mounted at X:.
pub(super) fn two_drives() -> Vec<HostDrive> {
    let drive = |number: u32, name: &str, parts: &[(u32, &str, &[&str])]| HostDrive {
        number,
        name: name.into(),
        size: 2 << 40,
        partitions: parts
            .iter()
            .map(|(part, kind, mounted)| HostPartition {
                number: *part,
                size: 1 << 30,
                kind: (*kind).into(),
                name: String::new(),
                mounted: mounted.iter().map(|point| point.to_string()).collect(),
                guid: format!("{name}'s part {part}"),
                start: u64::from(*part) << 30,
            })
            .collect(),
        windows: name == "Windows' SSD",
        serial: format!("{name}'s serial"),
        guid: format!("{name}'s table"),
    };
    let efi = (1, "EFI system", &[] as &[&str]);
    vec![
        drive(1, "Some SSD", &[efi, (2, "Linux root", &[]), (3, "Windows data", &["X:\\"])]),
        drive(0, "Windows' SSD", &[efi, (3, "Windows data", &["C:\\"])]),
    ]
}

/// The app's choice of these partitions of the first drive, or only their numbers if it hasn't them.
pub(super) fn source(partitions: &[u32]) -> DriveSource {
    two_drives()[0].source(partitions).unwrap_or_else(|| DriveSource::numbered(1, partitions))
}

/// The PC with its drives numbered anew: another one has the number of the machine's.
pub(super) fn renumbered() -> Vec<HostDrive> {
    let mut drives = two_drives();
    drives[0].number = 5;
    let mut other = two_drives().remove(0);
    other.name = "Other SSD".into();
    (other.serial, other.guid) = ("other serial".into(), "other table".into());
    for part in &mut other.partitions {
        part.guid = format!("other part {}", part.number);
    }
    drives.push(other);
    drives
}

pub(super) fn ask_admin(
    service: &Arc<Service<Pretend>>,
    administrator: bool,
    request: Request,
) -> Vec<Answer> {
    let (answers, received) = channel();
    service.answer(request, &mut Admin { answers, administrator });
    received.try_iter().collect()
}

pub(super) fn from_drive(setup: &Setup, name: &str, partitions: &[u32]) -> Request {
    let machine = NewMachine { drive: Some(source(partitions)), ..new_machine(setup, name) };
    Request::Create { machine }
}

pub(super) fn refused(answers: &[Answer]) -> String {
    match answers {
        [Answer::Refused { reason }] => reason.clone(),
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn only_an_administrator_lists_drives_or_makes_a_machine_from_one() {
    let setup = setup("drive-admin", Pretend::default());
    assert!(refused(&ask_admin(&setup.service, false, Request::Drives)).contains("administrator"));
    assert!(
        matches!(ask_admin(&setup.service, true, Request::Drives).as_slice(), [Answer::Drives { drives }] if drives.len() == 2)
    );
    let asked = ask_admin(&setup.service, false, from_drive(&setup, "arch", &[1, 2]));
    assert!(refused(&asked).contains("administrator"));
    assert!(!setup.root.join("machines").join("arch").exists());
}

#[test]
fn a_machine_from_a_drive_is_made_with_no_disk_and_starts_only_for_an_administrator() {
    let setup = setup("drive-make", Pretend::default());
    let made = ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    assert!(matches!(made.as_slice(), [Answer::Done { reason: None }]), "{made:?}");
    let disk = setup.service.machines.store.disk("arch");
    assert!(!disk.exists());
    let record = Record::load(&disk).unwrap();
    assert_eq!((record.guest, record.installed), (Guest::Linux, true));
    match ask_admin(&setup.service, true, Request::Status).as_slice() {
        [Answer::Status { machines, .. }] => {
            assert_eq!(machines[0].drive, Some(source(&[1, 2])));
        }
        other => panic!("{other:?}"),
    }
    let started = ask_admin(&setup.service, false, Request::Start { name: "arch".into() });
    assert!(refused(&started).contains("administrator"));
    for request in [
        Request::Grow { name: "arch".into(), size_gb: 256 },
        Request::Snapshot { name: "arch".into(), label: "a".into() },
        Request::Move { name: "arch".into(), folder: setup.root.join("elsewhere") },
        Request::Duplicate { name: "arch".into(), copy: None, folder: None },
    ] {
        assert!(refused(&ask_admin(&setup.service, true, request)).contains("no disk of its own"));
    }
}

#[test]
fn a_mounted_missing_or_taken_partition_is_refused() {
    let setup = setup("drive-refused", Pretend::default());
    assert!(
        refused(&ask_admin(&setup.service, true, from_drive(&setup, "a", &[2, 3]))).contains("mounted at X:")
    );
    assert!(
        refused(&ask_admin(&setup.service, true, from_drive(&setup, "a", &[9]))).contains("no partition 9")
    );
    assert!(refused(&ask_admin(&setup.service, true, from_drive(&setup, "a", &[]))).contains("Choose"));
    let windows_efi = NewMachine { drive: Some(DriveSource::numbered(0, &[1])), ..new_machine(&setup, "a") };
    let asked = ask_admin(&setup.service, true, Request::Create { machine: windows_efi });
    assert!(refused(&asked).contains("Windows runs from"));
    assert!(matches!(
        ask_admin(&setup.service, true, from_drive(&setup, "a", &[1, 2])).as_slice(),
        [Answer::Done { reason: None }]
    ));
    assert!(
        refused(&ask_admin(&setup.service, true, from_drive(&setup, "b", &[2]))).contains("a starts from")
    );
}

fn start(setup: &Setup) -> Vec<Answer> {
    ask_admin(&setup.service, true, Request::Start { name: "arch".into() })
}

fn confirm(setup: &Setup, administrator: bool, source: DriveSource) -> Vec<Answer> {
    ask_admin(&setup.service, administrator, Request::ConfirmDrive { name: "arch".into(), source })
}

/// The drive that the machine's settings have, in memory and on disk.
fn kept(setup: &Setup) -> DriveSource {
    let kept = setup.service.machines.lock()["arch"].settings.drive.clone().unwrap();
    assert_eq!(setup.service.machines().store.load()[0].1.drive.as_ref(), Some(&kept), "on disk too");
    kept
}

/// A machine from before a drive's identity was kept.
fn an_old_one(setup: &Setup) {
    ask_admin(&setup.service, true, from_drive(setup, "arch", &[1, 2]));
    let mut entries = setup.service.machines.lock();
    let entry = entries.get_mut("arch").unwrap();
    entry.settings.drive = Some(DriveSource::numbered(1, &[1, 2]));
    setup.service.machines.store.save("arch", &entry.settings).unwrap();
}

#[test]
fn a_machine_starts_from_its_drive_under_another_number_and_not_from_the_one_that_has_its_own() {
    let setup = setup("drive-moved", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    *setup.service.work.drives_now.lock().unwrap() = Some(renumbered());
    assert_eq!(start(&setup), [Answer::Ok]);

    let mut without = renumbered();
    without.remove(0);
    let setup = self::setup("drive-gone", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    *setup.service.work.drives_now.lock().unwrap() = Some(without);
    let said = refused(&start(&setup));
    assert!(
        said.starts_with("arch can't start. It starts from partitions 1, 2 of Some SSD (2.2 TB), "),
        "{said}"
    );
    assert!(said.contains("Drive 1 is Other SSD (2.2 TB) now: "), "{said}");
    assert!(setup.service.work.booted.lock().unwrap().is_empty(), "nothing was begun");
    assert_eq!(kept(&setup), source(&[1, 2]));
}

#[test]
fn a_machine_with_only_a_drives_number_starts_once_the_drive_is_confirmed() {
    let setup = setup("drive-old", Pretend::default());
    an_old_one(&setup);
    let said = refused(&start(&setup));
    assert!(said.contains("Drive 1 is Some SSD (2.2 TB) now. Confirm the drive in the app"), "{said}");
    assert!(setup.service.work.booted.lock().unwrap().is_empty(), "nothing was begun");
    // Its number confirms nothing, nor does somebody who is no administrator.
    refused(&confirm(&setup, true, DriveSource::numbered(1, &[1, 2])));
    assert!(refused(&confirm(&setup, false, source(&[1, 2]))).contains("administrator"));
    assert_eq!(kept(&setup), DriveSource::numbered(1, &[1, 2]));

    assert_eq!(confirm(&setup, true, source(&[1, 2])), [Answer::Done { reason: None }]);
    assert_eq!(kept(&setup), source(&[1, 2]));
    assert_eq!(start(&setup), [Answer::Ok]);
}

/// What was shown is what is confirmed: if the number is another drive's by then, nothing is kept.
#[test]
fn only_a_drive_that_is_there_and_free_is_confirmed_and_only_for_a_machine_that_is_off() {
    let setup = setup("drive-confirm", Pretend::default());
    an_old_one(&setup);
    let mut without = renumbered();
    let own = without.remove(0);
    *setup.service.work.drives_now.lock().unwrap() = Some(without);
    assert!(
        refused(&confirm(&setup, true, source(&[1, 2]))).contains("isn't there any more as it was shown")
    );
    *setup.service.work.drives_now.lock().unwrap() = None;
    let mounted = refused(&confirm(&setup, true, source(&[1, 3])));
    assert!(mounted.contains("mounted at X:"), "{mounted}");
    let windows = two_drives()[1].source(&[1]).unwrap();
    assert!(refused(&confirm(&setup, true, windows)).contains("Windows runs from"));
    assert_eq!(kept(&setup), DriveSource::numbered(1, &[1, 2]));

    // Another machine's partition isn't, by what it is and whatever its number.
    *setup.service.work.drives_now.lock().unwrap() = Some(renumbered());
    let taken = NewMachine { drive: own.source(&[2]), ..new_machine(&setup, "b") };
    let made = ask_admin(&setup.service, true, Request::Create { machine: taken });
    assert_eq!(made, [Answer::Done { reason: None }]);
    assert!(refused(&confirm(&setup, true, source(&[1, 2]))).contains("b starts from"));

    setup.service.machines.lock().get_mut("arch").unwrap().state = State::Running;
    let running = refused(&confirm(&setup, true, own.source(&[1]).unwrap()));
    assert!(running.contains("arch is"), "{running}");
    ask_admin(&setup.service, true, Request::Create { machine: new_machine(&setup, "win") });
    let own_disk = Request::ConfirmDrive { name: "win".into(), source: source(&[1]) };
    assert!(refused(&ask_admin(&setup.service, true, own_disk)).contains("disk of its own"));
}

#[test]
fn a_new_machine_needs_more_than_a_drives_number() {
    let setup = setup("drive-numbered", Pretend::default());
    let machine =
        NewMachine { drive: Some(DriveSource::numbered(1, &[1, 2])), ..new_machine(&setup, "arch") };
    assert!(
        refused(&ask_admin(&setup.service, true, Request::Create { machine })).contains("Choose it again")
    );
    assert!(!setup.root.join("machines").join("arch").exists());
}

#[test]
fn a_report_says_nothing_that_tells_a_drive_apart() {
    let setup = setup("drive-report", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    let sent = ask_admin(&setup.service, true, Request::ReportFiles { machine: Some("arch".into()) });
    let settings = sent
        .iter()
        .find_map(|answer| match answer {
            Answer::ReportPart { name, text } if name == "machine.json" => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(settings["drive"], serde_json::json!({"drive": 1, "partitions": [1, 2]}));
    let everything = format!("{sent:?}");
    for word in ["serial", "table", "'s part"] {
        assert!(!everything.contains(word), "{word}");
    }
}

/// Readies a setup and keeps a list, as if both were the machine's, and says which are left.
fn setup_files(setup: &Setup) -> impl Fn() -> (bool, bool) {
    let disk = setup.service.machines().store.disk("arch");
    let (readied, list) = (files::setup_disk(&disk), files::kept_manifest(&disk));
    fs::write(&readied, "readied").unwrap();
    fs::write(&list, "list").unwrap();
    move || (readied.exists(), list.exists())
}

#[test]
fn what_was_readied_and_kept_for_a_system_goes_when_the_machine_gets_another() {
    let confirmed = |name: &str, old: bool, drives: Vec<HostDrive>, number: u32| {
        let setup = setup(name, Pretend::default());
        ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
        if old {
            setup.service.machines.lock().get_mut("arch").unwrap().settings.drive =
                Some(DriveSource::numbered(1, &[1, 2]));
        }
        let left = setup_files(&setup);
        let source = drives.iter().find(|drive| drive.number == number).unwrap().source(&[1, 2]).unwrap();
        *setup.service.work.drives_now.lock().unwrap() = Some(drives);
        assert_eq!(confirm(&setup, true, source.clone()), [Answer::Done { reason: None }]);
        assert_eq!(kept(&setup), source);
        let events = setup.service.machines().watch("arch").unwrap().0;
        let told = |event: &Event| matches!(event, Event::Note(said) if said.ends_with("Ready it again."));
        assert!(events.iter().any(told), "{events:?}");
        left()
    };
    assert_eq!(confirmed("drive-files-other", false, renumbered(), 1), (false, false));
    assert_eq!(confirmed("drive-files-number", true, two_drives(), 1), (false, false));
    let mut grown = two_drives();
    grown[0].partitions[1].size += 1 << 30;
    assert_eq!(confirmed("drive-files-grown", false, grown, 1), (false, true), "the same system's list");
}

#[test]
fn a_drive_isnt_confirmed_while_the_last_systems_files_cant_be_deleted() {
    for which in [files::setup_disk, files::kept_manifest] {
        let setup = setup("drive-files-held", Pretend::default());
        ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
        // A folder in its place can't be deleted as a file.
        fs::create_dir(which(&setup.service.machines().store.disk("arch"))).unwrap();
        *setup.service.work.drives_now.lock().unwrap() = Some(renumbered());
        let other = renumbered().pop().unwrap().source(&[1, 2]).unwrap();
        let said = refused(&confirm(&setup, true, other));
        assert!(
            said.starts_with("arch's drive wasn't changed. ") && said.contains("couldn't be deleted"),
            "{said}"
        );
        assert_eq!(kept(&setup), source(&[1, 2]));
    }
}

#[test]
fn two_drives_that_say_the_same_are_said_to_do_so() {
    let setup = setup("drive-alike", Pretend::default());
    ask_admin(&setup.service, true, from_drive(&setup, "arch", &[1, 2]));
    let mut drives = two_drives();
    drives.push(HostDrive { number: 7, ..drives[0].clone() });
    *setup.service.work.drives_now.lock().unwrap() = Some(drives);
    for asked in [
        confirm(&setup, true, source(&[1, 2])),
        ask_admin(&setup.service, true, from_drive(&setup, "arch-2", &[1, 2])),
        start(&setup),
    ] {
        let said = refused(&asked);
        assert!(said.contains("Drives 1 and 7 both say") && said.contains("Take one of them out"), "{said}");
    }
}
