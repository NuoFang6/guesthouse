use super::*;
use crate::machine::Guest;
use serde_json::{Value, json};
use std::cell::Cell;
use std::fs;

struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("gh-identity-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// As a machine's start does it.
pub(crate) fn identify(
    disk: &Path,
    new: impl FnOnce() -> Result<MachineId, String>,
) -> Result<MachineId, String> {
    let mut record = Record::load(disk)?;
    let id = record.identify(disk, new)?;
    record.save(disk)?;
    Ok(id)
}

fn made(id: u128) -> impl FnOnce() -> Result<MachineId, String> {
    move || Ok(MachineId(id))
}

fn none_made() -> Result<MachineId, String> {
    panic!("it has an id")
}

fn kept(disk: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(Record::path(disk)).unwrap()).unwrap()
}

#[test]
fn a_machine_keeps_the_id_it_was_given_first() {
    let folder = Folder::new("kept");
    let disk = folder.0.join("ubuntu.vhdx");
    Record { guest: Guest::Linux, installed: true, ..Record::default() }.save(&disk).unwrap();
    assert_eq!(Record::load(&disk).unwrap().id(&disk), None, "a machine from before there were ids");

    assert_eq!(identify(&disk, made(7)), Ok(MachineId(7)));
    assert_eq!(identify(&disk, none_made), Ok(MachineId(7)));
    let record = Record::load(&disk).unwrap();
    assert!(record.guest == Guest::Linux && record.installed, "what else the record holds stays");
    // What a boot writes doesn't change it.
    Record::keep_screen(&disk, "ab".repeat(32), &mut false).unwrap();
    assert_eq!(identify(&disk, none_made), Ok(MachineId(7)));

    // A Windows machine from before there were records gets one that says no more than none did.
    let old = folder.0.join("old.vhdx");
    assert_eq!(identify(&old, made(8)), Ok(MachineId(8)));
    assert_eq!(Record { identity: None, ..Record::load(&old).unwrap() }, Record::default());

    // With no number there is no id, and nothing is written.
    let without = folder.0.join("without.vhdx");
    assert_eq!(identify(&without, || Err("no numbers".into())), Err("no numbers".into()));
    assert!(!Record::path(&without).exists());
}

#[test]
fn a_disk_named_another_way_is_still_the_machines() {
    let folder = Folder::new("named");
    let disk = folder.0.join("win.vhdx");
    identify(&disk, made(7)).unwrap();
    if cfg!(windows) {
        let text = disk.to_str().unwrap();
        for same in [text.to_uppercase(), text.replace('\\', "/"), format!(r"\\?\{text}")] {
            assert_eq!(identify(Path::new(&same), none_made), Ok(MachineId(7)), "{same}");
        }
    }
    let short = Path::new("a-machine-that-is-not-there.vhdx");
    let record = Record { identity: Some(Identity::new(MachineId(9), short)), ..Record::default() };
    assert_eq!(record.id(&std::env::current_dir().unwrap().join(short)), Some(MachineId(9)));
}

#[test]
fn a_copy_gets_an_id_of_its_own_and_the_original_keeps_its() {
    let folder = Folder::new("copy");
    let disk = folder.0.join("win.vhdx");
    Record { installed: true, ..Record::default() }.save(&disk).unwrap();
    identify(&disk, made(7)).unwrap();
    let elsewhere = folder.0.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    for (copy, number) in [(folder.0.join("win2.vhdx"), 8), (elsewhere.join("win.vhdx"), 9)] {
        fs::copy(Record::path(&disk), Record::path(&copy)).unwrap();
        assert_eq!(Record::load(&copy).unwrap().id(&copy), None, "it isn't the copy's");
        assert_eq!(identify(&copy, made(number)), Ok(MachineId(number)));
        assert_eq!(identify(&copy, none_made), Ok(MachineId(number)));
        assert!(Record::load(&copy).unwrap().installed);
    }
    assert_eq!(identify(&disk, none_made), Ok(MachineId(7)));
}

#[test]
fn an_id_is_kept_as_text_and_a_broken_one_is_an_error_and_not_a_new_id() {
    let folder = Folder::new("text");
    let disk = folder.0.join("win.vhdx");
    identify(&disk, made(0xab)).unwrap();
    assert_eq!(kept(&disk)["identity"]["id"], json!("000000000000000000000000000000ab"));
    for broken in [json!("ab"), json!(171), json!("+00000000000000000000000000000ab"), json!("")] {
        let mut record = kept(&disk);
        record["identity"]["id"] = broken.clone();
        fs::write(Record::path(&disk), record.to_string()).unwrap();
        let called = Cell::new(false);
        let new = || {
            called.set(true);
            Ok(MachineId(1))
        };
        assert!(identify(&disk, new).is_err() && !called.get(), "{broken}");
    }
}

/// The record as it was before it had ids, which is how an older version reads it.
#[test]
fn an_older_version_reads_a_record_with_an_id() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Before {
        guest: Guest,
        #[serde(default)]
        installer: Option<PathBuf>,
        #[serde(default)]
        installed: bool,
        #[serde(default)]
        mac: Option<String>,
        #[serde(default)]
        screen: Option<String>,
        #[serde(default)]
        desktop: Option<crate::machine::Desktop>,
    }
    let folder = Folder::new("older");
    let disk = folder.0.join("ubuntu.vhdx");
    Record { guest: Guest::Linux, installed: true, mac: Some("00".into()), ..Record::default() }
        .save(&disk)
        .unwrap();
    identify(&disk, made(7)).unwrap();
    assert_eq!(
        serde_json::from_value::<Before>(kept(&disk)).unwrap(),
        Before {
            guest: Guest::Linux,
            installer: None,
            installed: true,
            mac: Some("00".into()),
            screen: None,
            desktop: None
        }
    );
}
