// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;
use crate::install::fetch::{CurlTransport, Head};
use sha2::{Digest, Sha256};
use std::io::Write;

/// The byte every range the stand-in serves is made of.
const SERVED: u8 = 0x41;

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The ISO as a stand-in: every range is `SERVED` bytes, or starts with a wrong one when `corrupt`.
struct RangeTransport {
    corrupt: bool,
    calls: usize,
}

impl Transport for RangeTransport {
    fn head(&mut self, _url: &str) -> Result<Head, FetchError> {
        unreachable!("a driver is fetched with get_range alone")
    }

    fn get_from(
        &mut self,
        _url: &str,
        _from: u64,
        _out: &mut dyn Write,
        _progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), FetchError> {
        unreachable!("a driver is fetched with get_range alone")
    }

    fn text(&mut self, _url: &str) -> Result<String, FetchError> {
        unreachable!("a driver is fetched with get_range alone")
    }

    fn get_range(
        &mut self,
        url: &str,
        start: u64,
        end_inclusive: u64,
        out: &mut dyn Write,
    ) -> Result<(), FetchError> {
        assert_eq!(url, ISO_URL);
        self.calls += 1;
        let len = (end_inclusive - start + 1) as usize;
        let mut bytes = vec![SERVED; len];
        if self.corrupt {
            bytes[0] = 0x00;
        }
        out.write_all(&bytes).map_err(|e| FetchError::new(e.to_string()))
    }
}

/// A driver whose pinned checksums are those of what the stand-in serves, so it can be fetched.
fn served_driver() -> VirtioDriver {
    let pinned = |name: &'static str, offset: u64, size: u64| PinnedFile {
        name,
        offset,
        size,
        sha256: Box::leak(sha256_hex(&vec![SERVED; size as usize]).into_boxed_str()),
    };
    let files = vec![pinned("test.cat", 0, 10), pinned("test.inf", 4096, 20), pinned("test.sys", 8192, 30)];
    VirtioDriver { purpose: "test", folder: "windows-test-driver", inf: "test.inf", files: files.leak() }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gh-virtio-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_driver_is_fetched_once_and_then_kept() {
    let dir = scratch("kept");
    let driver = served_driver();
    let mut iso = RangeTransport { corrupt: false, calls: 0 };
    let folder = driver.fetch(&mut iso, &dir).unwrap();
    assert_eq!(iso.calls, 3);
    assert!(folder.join(driver.inf).is_file());
    let kept = driver.kept_files(&dir).unwrap();
    assert_eq!(kept.len(), 3);
    assert_eq!(driver.fetch(&mut iso, &dir).unwrap(), folder);
    assert_eq!(iso.calls, 3, "files already kept are not fetched again");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_bad_transfer_is_refused_and_leaves_nothing() {
    let dir = scratch("bad");
    for driver in [served_driver(), NETWORK, SERIAL] {
        let mut bad = RangeTransport { corrupt: true, calls: 0 };
        let err = driver.fetch(&mut bad, &dir).unwrap_err();
        assert_eq!(err.code.as_deref(), Some("checksum"));
        assert!(driver.kept_files(&dir).is_none());
        assert!(!driver.cache_dir(&dir).join(format!("{}.part", driver.files[0].name)).exists());
    }
    // Files of the right size but not the pinned contents are not kept either.
    let folder = NETWORK.cache_dir(&dir);
    for file in NETWORK.files {
        let fake = vec![b'x'; file.size as usize];
        assert_ne!(sha256_hex(&fake), file.sha256);
        fs::write(folder.join(file.name), fake).unwrap();
    }
    assert!(NETWORK.kept_files(&dir).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_driver_that_is_not_pinned_asks_nothing_of_the_network_and_has_no_files() {
    let dir = scratch("unpinned");
    let unpinned =
        VirtioDriver { purpose: "test", folder: "windows-test-driver", inf: "test.inf", files: &[] };
    assert!(!unpinned.is_pinned());
    let mut iso = RangeTransport { corrupt: false, calls: 0 };
    let err = unpinned.fetch(&mut iso, &dir).unwrap_err();
    assert_eq!(err.code.as_deref(), Some("not_pinned"));
    assert_eq!(iso.calls, 0);
    assert!(unpinned.kept_files(&dir).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_serial_driver_is_pinned_as_the_three_files_its_inf_needs() {
    assert!(SERIAL.is_pinned());
    let names: Vec<_> = SERIAL.files.iter().map(|file| file.name).collect();
    assert_eq!(names, ["vioser.cat", "vioser.inf", "vioser.sys"]);
    let dir = scratch("serial");
    let mut iso = RangeTransport { corrupt: false, calls: 0 };
    // What the stand-in serves is not the real driver, so the pins refuse it and keep nothing.
    let err = SERIAL.fetch(&mut iso, &dir).unwrap_err();
    assert_eq!(err.code.as_deref(), Some("checksum"));
    assert!(SERIAL.kept_files(&dir).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn every_pinned_driver_carries_its_own_inf_and_each_has_a_folder_of_its_own() {
    for driver in DRIVERS.iter().filter(|driver| driver.is_pinned()) {
        assert!(driver.files.iter().any(|file| file.name == driver.inf), "{}", driver.inf);
    }
    assert_ne!(NETWORK.folder, SERIAL.folder);
    assert_eq!(DRIVERS.map(|driver| driver.inf), ["netkvm.inf", "vioser.inf"]);
    assert!(DRIVERS.iter().all(|driver| driver.is_pinned()));
}

#[test]
#[ignore = "fetches 498 KB from fedorapeople.org to verify live byte ranges and hashes"]
fn live_range_download_matches_pinned_hashes() {
    let dir = std::env::temp_dir().join(format!("gh-netkvm-live-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut transport = CurlTransport;
    let folder = NETWORK.fetch(&mut transport, &dir).expect("live fetch");
    let files = NETWORK.kept_files(&dir).expect("all 4 cached and verified");
    assert_eq!(files.len(), 4);
    assert!(folder.join(NETWORK.inf).is_file());
    // Second call uses cached files without failing.
    let folder2 = NETWORK.fetch(&mut transport, &dir).expect("cached");
    assert_eq!(folder, folder2);
    let _ = fs::remove_dir_all(&dir);
}
