//! A machine of a distribution the service fetches: what's refused, the installer the cache has
//! used, and a download that isn't the distribution's ending the machine with words for a person.

use super::*;
use guesthouse_catalog_core::debian_amd64::DEBIAN_RELEASE;
use std::collections::HashMap;

macro_rules! data {
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../shared/update-check/tests/data/", $name))
    };
}

const DEBIAN_ISO: &str = "debian-13.8.0-amd64-netinst.iso";
const DEBIAN_SUM: &str = "3770c7a54890f7574a68a8b402e553806a81d6bccfb379554caad3a9a857931e";

/// Debian's server, with its signed list as it was published and a disc that isn't the one listed.
struct Debian(HashMap<String, Vec<u8>>);

impl Debian {
    fn new() -> Box<Debian> {
        let files = [
            ("SHA256SUMS".to_owned(), data!("debian-SHA256SUMS").to_vec()),
            ("SHA256SUMS.sign".to_owned(), data!("debian-SHA256SUMS.sign").to_vec()),
            (DEBIAN_ISO.to_owned(), b"not Debian's disc".to_vec()),
        ];
        Box::new(Debian(
            files.into_iter().map(|(name, bytes)| (format!("{DEBIAN_RELEASE}{name}"), bytes)).collect(),
        ))
    }
}

impl crate::fetch::Net for Debian {
    fn small(&self, url: &str) -> Result<Vec<u8>, String> {
        self.0.get(url).cloned().ok_or_else(|| "404".into())
    }

    fn size(&self, url: &str) -> Option<u64> {
        self.0.get(url).map(|bytes| bytes.len() as u64)
    }

    fn download(&self, url: &str, part: &Path, seen: &mut dyn FnMut()) -> Result<(), String> {
        fs::write(part, self.0.get(url).ok_or("404")?).unwrap();
        seen();
        Ok(())
    }
}

fn debian_machine(setup: &Setup, name: &str) -> NewMachine {
    NewMachine { image: PathBuf::new(), distro: Some(Distro::Debian), ..new_machine(setup, name) }
}

#[test]
fn a_distribution_with_an_image_or_a_drive_or_no_way_to_fetch_is_refused() {
    let setup = setup("distro-refusals", Pretend { downloads: Some(Debian::new()), ..Pretend::default() });
    let refusal = |machine: NewMachine| match ask(&setup.service, Request::Create { machine }).as_slice() {
        [Answer::Refused { reason }] => reason.clone(),
        other => panic!("{other:?}"),
    };
    let both = NewMachine { image: setup.root.join("image.iso"), ..debian_machine(&setup, "deb") };
    assert!(refusal(both).contains("Choose Debian, or an image of your own, not both"));
    let drive = super::drive::source(&[1, 2]);
    let from_drive = NewMachine { drive: Some(drive), ..debian_machine(&setup, "deb") };
    // Asked of `create` itself, past the pipe's own rule that only an administrator names a drive.
    let (answers, received) = channel();
    setup.service.create(from_drive, &mut Window { answers, readable: true, gone: false });
    let said = match received.try_iter().collect::<Vec<_>>().as_slice() {
        [Answer::Refused { reason }] => reason.clone(),
        other => panic!("{other:?}"),
    };
    assert!(said.contains("isn't given Debian's installer"), "{said}");
    assert!(status(&setup.service).is_empty());

    let offline = self::setup("distro-offline", Pretend::default());
    let answers = ask(&offline.service, Request::Create { machine: debian_machine(&offline, "deb") });
    assert!(
        matches!(answers.as_slice(), [Answer::Refused { reason }] if reason.contains("can't download Debian"))
    );
}

#[test]
fn a_checked_installer_in_the_cache_is_what_the_machine_is_made_from() {
    let setup = setup("distro-cached", Pretend { downloads: Some(Debian::new()), ..Pretend::default() });
    let cached = setup.service.machines().store.images().join("debian");
    fs::create_dir_all(&cached).unwrap();
    fs::write(cached.join(DEBIAN_ISO), b"checked before").unwrap();
    fs::write(cached.join("debian-13.8.0-amd64-netinst.sha256"), DEBIAN_SUM).unwrap();
    let answers = ask(&setup.service, Request::Create { machine: debian_machine(&setup, "deb") });
    assert_eq!(answers.last(), Some(&Answer::Done { reason: None }));
    let note = |text: &str| Answer::Event { event: Event::Note(text.into()) };
    assert!(answers.contains(&note("Looking up Debian's newest release.")));
    let prepared = setup.service.work.prepared.lock().unwrap().clone();
    assert_eq!(prepared[0].image, cached.join(DEBIAN_ISO));
    let listed: Vec<String> = status(&setup.service).into_iter().map(|machine| machine.name).collect();
    assert_eq!(listed, ["deb"], "the cache is never listed as a machine");
}

#[test]
fn a_download_that_isnt_the_distribution_s_ends_the_machine_in_words() {
    let setup = setup("distro-wrong", Pretend { downloads: Some(Debian::new()), ..Pretend::default() });
    let answers = ask(&setup.service, Request::Create { machine: debian_machine(&setup, "deb") });
    let Some(Answer::Done { reason: Some(reason) }) = answers.last() else { panic!("{answers:?}") };
    assert!(
        reason.starts_with("The download of Debian 13.8.0 isn't the file its publisher signed"),
        "{reason}"
    );
    assert!(answers.iter().any(|answer| matches!(answer,
        Answer::Event { event: Event::Note(text) } if text.starts_with("Downloading Debian 13.8.0"))));
    assert!(setup.service.work.prepared.lock().unwrap().is_empty(), "nothing is made from it");
    assert!(status(&setup.service).is_empty());
    assert!(!setup.service.machines().store.folder("deb").exists());
    let cached = setup.service.machines().store.images().join("debian");
    assert_eq!(fs::read_dir(cached).unwrap().count(), 0, "the download is deleted");
}
