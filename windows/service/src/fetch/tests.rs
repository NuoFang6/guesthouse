//! The fetch with the distributions' own signed files, saved as they were published, and a network
//! that's a map of addresses to bytes, so no test reaches a server.

use super::*;
use guesthouse_catalog_core::{arch_x86_64, debian_amd64, fedora_x86_64, ubuntu_amd64};
use guesthouse_control::Event;
use guesthouse_host_windows::events::Kept;
use std::collections::HashMap;
use std::sync::Mutex;

macro_rules! data {
    ($path:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../", $path)).as_slice()
    };
}

const UBUNTU_SUMS: &[u8] = data!("linux/app-core/tests/catalog/releases-ubuntu-26.04-SHA256SUMS");
const UBUNTU_SIGNATURE: &[u8] = data!("linux/app-core/tests/catalog/releases-ubuntu-26.04-SHA256SUMS.gpg");
const DEBIAN_SUMS: &[u8] = data!("shared/update-check/tests/data/debian-SHA256SUMS");
const DEBIAN_SIGNATURE: &[u8] = data!("shared/update-check/tests/data/debian-SHA256SUMS.sign");
const FEDORA_CHECKSUM: &[u8] = data!("shared/update-check/tests/data/fedora-45-CHECKSUM");
const ARCH_SIGNATURE: &[u8] = data!("shared/update-check/tests/data/archlinux-x86_64.iso.sig");
/// A key made with `gpg` for the openpgp tests, and a file it signed, standing in for Arch's ISO.
const TEST_KEY: &[u8] = data!("shared/update-check/tests/data/test_ed25519_key.bin");
const TEST_FINGERPRINT: &str = "616cc2d06397549facf7d3b90a34ec597761b831";
const TEST_FILE: &[u8] = data!("shared/update-check/tests/data/eddsa-message.txt");
const TEST_SIGNATURE: &[u8] = data!("shared/update-check/tests/data/eddsa-message.sig");

const DEBIAN_ISO: &str = "debian-13.8.0-amd64-netinst.iso";
const DEBIAN_SUM: &str = "3770c7a54890f7574a68a8b402e553806a81d6bccfb379554caad3a9a857931e";

/// A network that has the files it's given, by address, and says what was downloaded.
#[derive(Default)]
struct Fake {
    files: HashMap<String, Vec<u8>>,
    /// A download stops after this many bytes of the file have come, as a dropped connection does.
    cut: Option<usize>,
    downloads: Mutex<Vec<String>>,
}

impl Fake {
    fn with(files: &[(&str, &[u8])]) -> Fake {
        Fake {
            files: files.iter().map(|(url, bytes)| ((*url).to_owned(), bytes.to_vec())).collect(),
            ..Fake::default()
        }
    }

    fn downloads(&self) -> Vec<String> {
        self.downloads.lock().unwrap().clone()
    }
}

impl Net for Fake {
    fn small(&self, url: &str) -> Result<Vec<u8>, String> {
        self.files.get(url).cloned().ok_or_else(|| "curl: (6) Could not resolve host".to_owned())
    }

    fn size(&self, url: &str) -> Option<u64> {
        self.files.get(url).map(|bytes| bytes.len() as u64)
    }

    fn download(&self, url: &str, part: &Path, seen: &mut dyn FnMut()) -> Result<(), String> {
        self.downloads.lock().unwrap().push(url.to_owned());
        let bytes = self.files.get(url).ok_or("curl: (22) The requested URL returned error: 404")?;
        let have = fs::metadata(part).map_or(0, |found| found.len() as usize);
        let end = self.cut.map_or(bytes.len(), |cut| cut.min(bytes.len()));
        let mut file = fs::OpenOptions::new().create(true).append(true).open(part).unwrap();
        std::io::Write::write_all(&mut file, &bytes[have.min(end)..end]).unwrap();
        seen();
        if end < bytes.len() {
            return Err("curl: (18) transfer closed with outstanding read data remaining".into());
        }
        Ok(())
    }
}

/// A folder of the test's own, empty.
fn scratch(test: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("gh-fetch-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

fn plenty(_: &Path) -> Result<u64, String> {
    Ok(u64::MAX)
}

fn sum(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn notes(kept: &Kept) -> Vec<String> {
    let events = kept.0.lock().unwrap();
    events
        .iter()
        .filter_map(|event| if let Event::Note(text) = event { Some(text.clone()) } else { None })
        .collect()
}

fn changed(bytes: &[u8], at: usize) -> Vec<u8> {
    let mut out = bytes.to_vec();
    out[at] ^= 1;
    out
}

fn debian_net(sums: &[u8]) -> Fake {
    let release = debian_amd64::DEBIAN_RELEASE;
    Fake::with(&[
        (&format!("{release}SHA256SUMS"), sums),
        (&format!("{release}SHA256SUMS.sign"), DEBIAN_SIGNATURE),
        (&format!("{release}{DEBIAN_ISO}"), b"not Debian's disc"),
    ])
}

#[test]
fn ubuntu_s_disc_is_taken_from_its_signed_list() {
    let release = ubuntu_amd64::UBUNTU_RELEASE;
    let sums = format!("{release}SHA256SUMS");
    let signature = format!("{release}SHA256SUMS.gpg");
    let wanted = wanted(Distro::Ubuntu, &Fake::with(&[(&sums, UBUNTU_SUMS), (&signature, UBUNTU_SIGNATURE)]));
    let wanted = wanted.unwrap();
    assert_eq!(wanted.name, "ubuntu-26.04.1-live-server-amd64.iso");
    assert_eq!(wanted.url, format!("{release}ubuntu-26.04.1-live-server-amd64.iso"));
    assert_eq!(wanted.sha256, "cc8a95cde20f6ced61a322420de00f10cc3c90ced545daa46cb9c1a117f1d927");
    let tampered = changed(UBUNTU_SUMS, 0);
    let net = Fake::with(&[(&sums, &tampered), (&signature, UBUNTU_SIGNATURE)]);
    assert!(matches!(super::wanted(Distro::Ubuntu, &net), Err(Lookup::Refused(_))));
}

#[test]
fn debian_s_netinst_is_taken_from_its_signed_list() {
    let wanted = wanted(Distro::Debian, &debian_net(DEBIAN_SUMS)).unwrap();
    assert_eq!((wanted.name.as_str(), wanted.sha256.as_str()), (DEBIAN_ISO, DEBIAN_SUM));
    assert_eq!(wanted.url, format!("{}{DEBIAN_ISO}", debian_amd64::DEBIAN_RELEASE));
    assert_eq!(wanted.signed, None);
    let Err(Lookup::Refused(why)) = super::wanted(Distro::Debian, &debian_net(&changed(DEBIAN_SUMS, 10)))
    else {
        panic!("a changed list was taken");
    };
    assert!(why.contains("isn't signed by Debian's key"), "{why}");
    assert!(matches!(super::wanted(Distro::Debian, &Fake::default()), Err(Lookup::Unreached(_))));
}

#[test]
fn fedora_s_dvd_is_named_by_its_releases_and_summed_by_its_signed_checksums() {
    let folder = "https://download.fedoraproject.org/pub/fedora/linux/releases/45/Server/x86_64/iso/";
    let releases = format!(
        r#"[{{"version": "45", "link": "{folder}Fedora-Server-netinst-x86_64-45-1.4.iso"}},
            {{"version": "45", "link": "{folder}Fedora-Server-dvd-x86_64-45-1.4.iso"}}]"#
    );
    let checksum = format!("{folder}Fedora-Server-45-1.4-x86_64-CHECKSUM");
    let net =
        Fake::with(&[(fedora_x86_64::FEDORA_RELEASES, releases.as_bytes()), (&checksum, FEDORA_CHECKSUM)]);
    let wanted = wanted(Distro::Fedora, &net).unwrap();
    assert_eq!(wanted.name, "Fedora-Server-dvd-x86_64-45-1.4.iso");
    assert_eq!(wanted.url, format!("{folder}Fedora-Server-dvd-x86_64-45-1.4.iso"));
    assert_eq!(wanted.sha256, "fcc0f623708ddbd7656df152510ba018bad618bfc99879e73809255fb11a48ff");
    let tampered = String::from_utf8_lossy(FEDORA_CHECKSUM).replace("fcc0f6", "fcc0f7");
    let net = Fake::with(&[
        (fedora_x86_64::FEDORA_RELEASES, releases.as_bytes()),
        (&checksum, tampered.as_bytes()),
    ]);
    assert!(matches!(super::wanted(Distro::Fedora, &net), Err(Lookup::Refused(_))));
}

#[test]
fn arch_s_iso_is_named_by_its_list_and_carries_its_own_signature() {
    let release = arch_x86_64::ARCH_RELEASE;
    let iso = "archlinux-2026.12.01-x86_64.iso";
    let sums = format!("{}  {iso}\n{}  archlinux-x86_64.iso\n", "ab".repeat(32), "cd".repeat(32));
    let signature = format!("{release}{iso}.sig");
    let net =
        Fake::with(&[(&format!("{release}sha256sums.txt"), sums.as_bytes()), (&signature, ARCH_SIGNATURE)]);
    let wanted = wanted(Distro::Arch, &net).unwrap();
    assert_eq!((wanted.name.as_str(), wanted.sha256), (iso, "ab".repeat(32)));
    let signed = wanted.signed.unwrap();
    assert_eq!(
        (signed.fingerprint, signed.signature.as_slice()),
        (arch_x86_64::ARCH_SIGNING_FINGERPRINT, ARCH_SIGNATURE)
    );
    let net = Fake::with(&[(&format!("{release}sha256sums.txt"), sums.as_bytes()), (&signature, b"junk")]);
    assert!(matches!(super::wanted(Distro::Arch, &net), Err(Lookup::Refused(_))));
}

/// An installer signed itself, as Arch's is, here the test key's file.
fn signed_wanted(bytes: &[u8]) -> Wanted {
    Wanted {
        name: "archlinux-2026.12.01-x86_64.iso".into(),
        url: "https://example.org/arch.iso".into(),
        sha256: sum(bytes),
        signed: Some(Signed {
            key: TEST_KEY,
            fingerprint: TEST_FINGERPRINT,
            signature: TEST_SIGNATURE.to_vec(),
        }),
    }
}

#[test]
fn a_download_is_checked_kept_and_then_reused_without_downloading() {
    let folder = scratch("kept");
    let net = Fake::with(&[("https://example.org/arch.iso", TEST_FILE)]);
    let kept = Kept::default();
    let file = fetch_wanted(&signed_wanted(TEST_FILE), &folder, &net, &kept, &plenty).unwrap();
    assert_eq!(file, folder.join("archlinux-2026.12.01-x86_64.iso"));
    assert_eq!(fs::read(&file).unwrap(), TEST_FILE);
    assert_eq!(
        fs::read_to_string(folder.join("archlinux-2026.12.01-x86_64.sha256")).unwrap(),
        sum(TEST_FILE)
    );
    assert!(!folder.join("archlinux-2026.12.01-x86_64.part").exists());
    let said = notes(&kept);
    assert!(said[0].starts_with("Downloading Arch Linux 2026.12.01 (0 MB)"), "{said:?}");
    assert!(said.last().unwrap().contains("is the file its publisher signed"), "{said:?}");

    let again = Kept::default();
    assert_eq!(fetch_wanted(&signed_wanted(TEST_FILE), &folder, &net, &again, &plenty).unwrap(), file);
    assert_eq!(net.downloads().len(), 1, "the second machine downloads nothing");
    assert!(notes(&again)[0].contains("downloaded and checked before"));
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn a_stopped_download_keeps_its_piece_and_goes_on_from_it() {
    let folder = scratch("resumed");
    let mut net = Fake::with(&[("https://example.org/arch.iso", TEST_FILE)]);
    net.cut = Some(40);
    let wanted = signed_wanted(TEST_FILE);
    let stopped = fetch_wanted(&wanted, &folder, &net, &Kept::default(), &plenty).unwrap_err();
    assert!(stopped.starts_with("Downloading Arch Linux 2026.12.01 stopped: curl: (18)"), "{stopped}");
    let part = folder.join("archlinux-2026.12.01-x86_64.part");
    assert_eq!(fs::read(&part).unwrap(), &TEST_FILE[..40]);
    net.cut = None;
    let file = fetch_wanted(&wanted, &folder, &net, &Kept::default(), &plenty).unwrap();
    assert_eq!(fs::read(file).unwrap(), TEST_FILE);
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn a_file_with_another_sum_or_signature_is_deleted_and_refused() {
    let folder = scratch("wrong");
    let part = folder.join("archlinux-2026.12.01-x86_64.part");
    // The right sum for what comes, which the key didn't sign.
    let other = changed(TEST_FILE, 3);
    let net = Fake::with(&[("https://example.org/arch.iso", &other)]);
    let refused = fetch_wanted(&signed_wanted(&other), &folder, &net, &Kept::default(), &plenty).unwrap_err();
    assert!(refused.contains("isn't the file its publisher signed, so it was deleted"), "{refused}");
    assert!(!part.exists() && !folder.join("archlinux-2026.12.01-x86_64.iso").exists());
    // What the key signed, with another sum given.
    let net = Fake::with(&[("https://example.org/arch.iso", TEST_FILE)]);
    let wanted = Wanted { sha256: sum(b"else"), ..signed_wanted(TEST_FILE) };
    assert!(fetch_wanted(&wanted, &folder, &net, &Kept::default(), &plenty).is_err());
    assert!(!part.exists());
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn a_download_with_no_room_for_it_is_not_begun() {
    let folder = scratch("room");
    let net = Fake::with(&[("https://example.org/arch.iso", TEST_FILE)]);
    let little = |_: &Path| Ok(1 << 20);
    let refused =
        fetch_wanted(&signed_wanted(TEST_FILE), &folder, &net, &Kept::default(), &little).unwrap_err();
    assert!(refused.contains("MB free"), "{refused}");
    assert!(net.downloads().is_empty());
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn a_newer_release_takes_the_older_one_s_place() {
    let folder = scratch("pruned");
    fs::write(folder.join("archlinux-2026.11.01-x86_64.iso"), b"old").unwrap();
    fs::write(folder.join("archlinux-2026.11.01-x86_64.sha256"), sum(b"old")).unwrap();
    fs::write(folder.join("archlinux-2026.10.01-x86_64.part"), b"ol").unwrap();
    let net = Fake::with(&[("https://example.org/arch.iso", TEST_FILE)]);
    fetch_wanted(&signed_wanted(TEST_FILE), &folder, &net, &Kept::default(), &plenty).unwrap();
    let mut left: Vec<String> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into())
        .collect();
    left.sort();
    assert_eq!(left, ["archlinux-2026.12.01-x86_64.iso", "archlinux-2026.12.01-x86_64.sha256"]);
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn debian_s_disc_comes_from_the_cache_its_list_names() {
    let cache = scratch("debian");
    let folder = cache.join("debian");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(DEBIAN_ISO), b"checked before").unwrap();
    fs::write(folder.join("debian-13.8.0-amd64-netinst.sha256"), DEBIAN_SUM).unwrap();
    let net = debian_net(DEBIAN_SUMS);
    let kept = Kept::default();
    assert_eq!(fetch(Distro::Debian, &cache, &net, &kept, &plenty).unwrap(), folder.join(DEBIAN_ISO));
    assert!(net.downloads().is_empty());
    assert_eq!(notes(&kept)[0], "Looking up Debian's newest release.");

    // With no network, the copy checked before is used, and said so.
    let offline = Kept::default();
    assert_eq!(
        fetch(Distro::Debian, &cache, &Fake::default(), &offline, &plenty).unwrap(),
        folder.join(DEBIAN_ISO)
    );
    assert!(notes(&offline)[1].contains("Debian 13.8.0, downloaded and checked before, is used"));

    // A list that isn't Debian's is refused even with a copy here.
    assert!(
        fetch(Distro::Debian, &cache, &debian_net(&changed(DEBIAN_SUMS, 10)), &Kept::default(), &plenty)
            .is_err()
    );
    let _ = fs::remove_dir_all(&cache);
}

#[test]
fn a_disc_that_isnt_the_one_debian_signed_is_deleted() {
    let cache = scratch("debian-wrong");
    let net = debian_net(DEBIAN_SUMS);
    let refused = fetch(Distro::Debian, &cache, &net, &Kept::default(), &plenty).unwrap_err();
    assert!(
        refused.starts_with("The download of Debian 13.8.0 isn't the file its publisher signed"),
        "{refused}"
    );
    assert_eq!(net.downloads().len(), 1);
    let left = fs::read_dir(cache.join("debian")).unwrap().count();
    assert_eq!(left, 0, "nothing of it is kept");
    // With no network and nothing here, the reason is the network's.
    let unreached = fetch(Distro::Debian, &cache, &Fake::default(), &Kept::default(), &plenty).unwrap_err();
    assert!(unreached.contains("could not be read: curl: (6)"), "{unreached}");
    let _ = fs::remove_dir_all(&cache);
}

/// Files that were downloaded by hand, by the names their addresses end in.
struct Here(PathBuf);

impl Net for Here {
    fn small(&self, url: &str) -> Result<Vec<u8>, String> {
        let name = url.rsplit('/').next().unwrap();
        fs::read(self.0.join(name)).map_err(|error| format!("{name}: {error}"))
    }

    fn size(&self, _: &str) -> Option<u64> {
        None
    }

    fn download(&self, url: &str, _: &Path, _: &mut dyn FnMut()) -> Result<(), String> {
        Err(format!("{url} isn't downloaded here."))
    }
}

/// `GUESTHOUSE_TEST_IMAGES` names a folder with an installer and its publisher's own lists. They're only read.
#[test]
#[ignore = "needs an installer that was downloaded by hand"]
fn an_installer_downloaded_by_hand_is_the_one_its_publisher_signed() {
    let folder = PathBuf::from(std::env::var_os("GUESTHOUSE_TEST_IMAGES").expect("GUESTHOUSE_TEST_IMAGES"));
    let named = folder.file_name().unwrap().to_owned();
    let distro = [Distro::Ubuntu, Distro::Fedora, Distro::Debian, Distro::Arch]
        .into_iter()
        .find(|distro| named == folder_of(*distro))
        .expect("the folder is named as in the service's cache");
    let wanted = wanted(distro, &Here(folder.clone())).unwrap();
    check(&folder.join(&wanted.name), &wanted, &rules::label(&wanted.name)).unwrap();
    println!("{} is signed, and its SHA-256 is {}", wanted.name, wanted.sha256);
}
