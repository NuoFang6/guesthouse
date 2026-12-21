// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! The graphics driver's package for a Windows guest, as a release publishes it, and how it is got.
//!
//! **What a release must produce** (written down for whoever builds releases). The signing happens where releases are built, with a key that never leaves there
//! and is not in git. The package is one file:
//!
//! - `guesthouse-guest-setup.exe`: the driver's setup program (`windows/setup` with its `guest`
//!   feature), signed. In it: `setup.ps1`, which gives the driver to Windows
//!   (`pnputil /add-driver ruxnwddm-full.inf /install`), says how it went on the serial port and
//!   signs nothing; the kernel driver with its INF and catalog, already signed; the user-mode
//!   drivers (Direct3D, Vulkan, OpenGL, and the 32-bit set); the display helper; the Kosmodrom
//!   panel; and, only while the driver is test signed, its public certificate, which the script
//!   then trusts before it turns test signing on.
//!
//! and a manifest, `guesthouse-windows-setup-latest.json`, published beside it:
//!
//! ```json
//! {"version": "0.3.240", "files": [
//!   {"name": "guesthouse-windows-driver-0.3.240-guesthouse-guest-setup.exe",
//!    "as": "guesthouse-guest-setup.exe", "sha256": "..."}
//! ], "signature": "..."}
//! ```
//!
//! Apps before the setup program read `guesthouse-windows-driver-latest.json`, a package of loose
//! files with an `install.ps1`, which stays published for them.
//!
//! `signature` is the release key's signature of the manifest's fields
//! (`guesthouse_update_check::driver_manifest`), which the package's workflow adds as it publishes it.
//! A package is fetched only when one of the release keys built into the app signed its manifest, and
//! every file is checked against the SHA-256 the signature covers, so what goes to a guest is what
//! the release key vouched for, wherever it was served from.
//!
//! The Windows driver's files are at `files.ruxn.com/p/guesthouse-windows-driver/<name>`, the owner's
//! file site, which serves a project's published files flat at `/p/<project>/<file>` (the layout the
//! other hosts' releases use). The project is its own, not the releases', because a package is
//! published by `.github/workflows/windows-pvg.yml` on its own schedule and with its own rules, and
//! the files site takes each workflow for one project. `name` is the published file name (with the
//! version in it, so a file is written once and never changes); `as` is its name in the package.
//! Only the manifest is replaced, by the next version. The guest's install puts the certificate in the guest's trusted stores and turns test
//! signing on by itself, so the tester never handles a certificate.
//!
//! `GUESTHOUSE_DRIVER_DIR` names a folder of the same files instead, for the lab.
//!
//! **A Linux guest's package** (`LINUX`) is published the same way, in a project of its own,
//! `files.ruxn.com/p/guesthouse-linux-driver/`, by `.github/workflows/linux-package.yml`, under
//! `guesthouse-linux-driver-latest.json`: `install.sh`, the `.deb` files it installs, and the
//! manifest, which goes to the guest with them so the guest knows the version it installed. Its
//! files and their words on the serial port are in `guest/drivers/linux-pvg/README.md`; `ubuntu` has the
//! guest's side of it.
//!
//! **A Debian guest's package** (`LINUX_DEBIAN`) is the same package made on Debian 13
//! (`make-package.sh` with Debian's cloud image as its build VM): its Mesa is built against
//! Debian's libraries and its `install.sh` takes Debian 13 alone. It is served from a project of
//! its own, `files.ruxn.com/p/guesthouse-linux-driver-debian/`, as its files have the same names
//! as Ubuntu's, under a manifest of the same name, which the guest reads by that name. The same
//! workflow, `linux-package.yml`, builds it in a Debian 13 container and publishes it there. When
//! it isn't up, the driver step says the download failed and offers to open Debian without it, and
//! `GUESTHOUSE_DRIVER_DIR` names a folder made by hand.

use super::fetch::{self, FetchError, Outcome, Request, Transport};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

/// Where the owner's file site serves the Linux driver's package: a project of its own, published by
/// `.github/workflows/linux-package.yml`.
pub const LINUX_BASE_URL: &str = "https://files.ruxn.com/p/guesthouse-linux-driver/";
/// Where it serves the Fedora guest's package (RPMs): a project of its own, published by
/// `.github/workflows/linux-package.yml`.
pub const LINUX_FEDORA_BASE_URL: &str = "https://files.ruxn.com/p/guesthouse-linux-driver-fedora/";
/// Where it serves the Debian guest's package: a project of its own, published by
/// `.github/workflows/linux-package.yml`.
pub const LINUX_DEBIAN_BASE_URL: &str = "https://files.ruxn.com/p/guesthouse-linux-driver-debian/";
/// Where it serves the Windows driver's package: a project of its own, published by
/// `.github/workflows/windows-pvg.yml`.
pub const WINDOWS_BASE_URL: &str = "https://files.ruxn.com/p/guesthouse-windows-driver/";
pub const MANIFEST_NAME: &str = "guesthouse-windows-setup-latest.json";

/// The one file the package is: the graphics driver's setup program (`windows/setup` built with
/// its `guest` feature), which carries the driver, the display helper and the Kosmodrom panel,
/// puts them in and takes them out again. `--silent` shows nothing and exits 0 when it worked.
pub const SETUP: &str = "guesthouse-guest-setup.exe";
/// The driver's INF; Windows keeps an installed package in its driver store under this name.
pub const INF: &str = "ruxnwddm-full.inf";
pub const REQUIRED: [&str; 1] = [SETUP];

/// One guest's package: the manifest it is published under, the folder a fetched one is kept in,
/// and the files it must hold by their names in it.
#[derive(Debug)]
pub struct Package {
    /// Where the file site serves the package's files, with the slash at the end.
    pub base: &'static str,
    pub manifest: &'static str,
    pub folder: &'static str,
    pub required: &'static [&'static str],
    /// Whether the manifest goes to the guest with the files.
    pub manifest_in_guest: bool,
}

pub const WINDOWS: Package = Package {
    base: WINDOWS_BASE_URL,
    manifest: MANIFEST_NAME,
    // Not `windows-driver`, where apps before the setup program keep packages of loose files.
    folder: "windows-setup",
    required: &REQUIRED,
    manifest_in_guest: false,
};

/// The script a Linux guest's package is installed with, run as root from its disk.
pub const LINUX_SCRIPT: &str = "install.sh";

pub const LINUX: Package = Package {
    base: LINUX_BASE_URL,
    manifest: "guesthouse-linux-driver-latest.json",
    folder: "linux-driver",
    required: &[LINUX_SCRIPT],
    manifest_in_guest: true,
};

/// Debian's: Ubuntu's in its shape, kept in a folder of its own.
pub const LINUX_DEBIAN: Package =
    Package { base: LINUX_DEBIAN_BASE_URL, folder: "linux-driver-debian", ..LINUX };

/// Fedora's: made on Fedora 45 as RPMs, with the same `install.sh` and manifest.
pub const LINUX_FEDORA: Package =
    Package { base: LINUX_FEDORA_BASE_URL, folder: "linux-driver-fedora", ..LINUX };

/// Files that hold a private key. A package with one is refused, whoever made it.
const PRIVATE_KEY_ENDINGS: [&str; 5] = [".pfx", ".p12", ".pvk", ".key", ".snk"];

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub macos_features_from: Option<String>,
    pub files: Vec<Entry>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    #[serde(rename = "as")]
    pub package_name: String,
    pub sha256: String,
    /// The file's size in bytes, when the publisher says (a manifest may leave it out, as the
    /// first ones did): it lets a download be checked for room and shown progress when the file
    /// site will not say how big a file is.
    #[serde(default)]
    pub size: Option<u64>,
}

impl Manifest {
    /// Reads a manifest and checks it names every file the package needs, once each, with
    /// names that stay in their folder, checksums that are SHA-256 and no private key, under a
    /// version that is three numbers, as the version is the name of the folder it is kept in.
    pub fn parse(text: &str) -> Result<Manifest, String> {
        Manifest::parse_for(&WINDOWS, text)
    }

    /// The same, for a manifest fetched from the file site: one of `keys` (public halves, in hex) has to
    /// have signed it, for this package. A package kept after it was fetched is read with `parse_for`, as
    /// it was checked when it came.
    pub fn parse_signed(package: &Package, text: &str, keys: &[&str]) -> Result<Manifest, String> {
        let manifest = Manifest::parse_for(package, text)?;
        if !guesthouse_update_check::driver_manifest::verify(text, package.manifest, keys) {
            return Err(
                "The driver's manifest is not signed by a Guesthouse release key, so its files are not used."
                    .to_owned(),
            );
        }
        Ok(manifest)
    }

    /// The same for any guest's package.
    pub fn parse_for(package: &Package, text: &str) -> Result<Manifest, String> {
        let manifest: Manifest =
            serde_json::from_str(text).map_err(|e| format!("The driver's manifest is not readable: {e}"))?;
        if !guesthouse_update_check::is_version(&manifest.version)
            || manifest.version.trim() != manifest.version
        {
            return Err(format!(
                "The driver's manifest says its version is {:?}, which is not three numbers.",
                manifest.version
            ));
        }
        for entry in &manifest.files {
            for name in [&entry.name, &entry.package_name] {
                if !is_file_name(name) {
                    return Err(format!("The driver's manifest names {name:?}, which is not a file name."));
                }
            }
            if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("The driver's manifest has no SHA-256 for {}.", entry.name));
            }
        }
        for &needed in package.required {
            let count = manifest.files.iter().filter(|e| e.package_name == needed).count();
            if count != 1 {
                return Err(format!(
                    "The driver's manifest must name {needed} once, and it names it {count} times."
                ));
            }
        }
        refuse_private_keys(manifest.files.iter().map(|e| e.package_name.as_str()))?;
        Ok(manifest)
    }
}

/// Whether `name` is a plain file name, kept in its folder and in the file site's address as it is:
/// letters, digits and `.`, `_`, `-`, `+`, `~`, not starting with a dot, and not too long for a Mac's
/// disk.
fn is_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+~".contains(&b))
}

fn refuse_private_keys<'a>(names: impl Iterator<Item = &'a str>) -> Result<(), String> {
    for name in names {
        let lower = name.to_ascii_lowercase();
        if PRIVATE_KEY_ENDINGS.iter().any(|ending| lower.ends_with(ending)) {
            return Err(format!(
                "The driver's package has {name}, which looks like a private key. Packages carry the public certificate only."
            ));
        }
    }
    Ok(())
}

/// Where a fetched package is kept: one folder for the version, with the manifest beside it.
fn folder_of(package: &Package, downloads: &Path, version: &str) -> PathBuf {
    downloads.join(package.folder).join(version)
}

/// Fetches the manifest and every file it names into `downloads`, each checked against its
/// SHA-256, and returns the folder holding the package under its own names.
pub fn fetch_package(transport: &mut dyn Transport, downloads: &Path) -> Result<PathBuf, FetchError> {
    fetch_package_of(&WINDOWS, transport, downloads)
}

/// The same for any guest's package.
pub fn fetch_package_of(
    package: &Package,
    transport: &mut dyn Transport,
    downloads: &Path,
) -> Result<PathBuf, FetchError> {
    fetch_package_checked(package, transport, downloads, |_, _| Ok(()))
}

pub(crate) fn fetch_package_checked(
    package: &Package,
    transport: &mut dyn Transport,
    downloads: &Path,
    check: impl FnOnce(&Manifest, &str) -> Result<(), String>,
) -> Result<PathBuf, FetchError> {
    let text = transport.text(&format!("{}{}", package.base, package.manifest))?;
    let manifest =
        Manifest::parse_signed(package, &text, &transport.release_keys()).map_err(FetchError::new)?;
    check(&manifest, &text).map_err(FetchError::new)?;
    let folder = folder_of(package, downloads, &manifest.version);
    let parts = folder.join("parts");
    for entry in &manifest.files {
        let url = format!("{}{}", package.base, entry.name);
        let request = Request {
            url: &url,
            folder: &parts,
            name: &entry.name,
            checksum: &entry.sha256,
            size: entry.size,
        };
        match fetch::download(transport, &request, &mut |_, _| true)? {
            Outcome::Done(path) => {
                fs::copy(&path, folder.join(&entry.package_name))
                    .map_err(|e| FetchError::new(format!("Cannot keep {}: {e}", entry.package_name)))?;
            }
            Outcome::Stopped => return Err(FetchError::new("The driver's download was stopped.")),
        }
    }
    fs::write(folder.join(package.manifest), text)
        .map_err(|e| FetchError::new(format!("Cannot keep the driver's manifest: {e}")))?;
    Ok(folder)
}

/// The package a fetch kept, found again and checked against its manifest, newest first. None
/// when there is none whole.
pub fn kept_package(downloads: &Path) -> Option<PathBuf> {
    kept_package_of(&WINDOWS, downloads)
}

/// The same for any guest's package.
fn cached_versions(package: &Package, downloads: &Path) -> Option<impl Iterator<Item = PathBuf>> {
    let versions = fs::read_dir(downloads.join(package.folder)).ok()?;
    let mut found: Vec<PathBuf> =
        versions.flatten().map(|e| e.path()).filter(|p| p.join(package.manifest).is_file()).collect();
    // By version number (0.3.36 is newer than 0.3.9), not by the folder's text. A folder whose
    // name is not three numbers sorts before every version, so it is only used when it is all there is.
    found.sort_by_key(|folder| folder.file_name().and_then(|n| n.to_str()).and_then(version_numbers));
    Some(found.into_iter().rev())
}

/// Only signed release files go on the install stick. The cache may also contain local
/// notes, older package contents or an interrupted download.
pub(super) fn release_files(package: &Package, folder: &Path, keys: &[&str]) -> Option<Vec<PathBuf>> {
    let path = folder.join(package.manifest);
    let text = fs::read_to_string(&path).ok()?;
    let manifest = Manifest::parse_signed(package, &text, keys).ok()?;
    if folder.file_name()?.to_str()? != manifest.version {
        return None;
    }
    let mut files = Vec::new();
    for entry in manifest.files {
        let file = folder.join(entry.package_name);
        if !fetch::sha256_of(&file).ok()?.eq_ignore_ascii_case(&entry.sha256) {
            return None;
        }
        files.push(file);
    }
    if package.manifest_in_guest {
        files.push(path);
    }
    Some(files)
}

pub(super) fn kept_release_files(package: &Package, downloads: &Path, keys: &[&str]) -> Option<Vec<PathBuf>> {
    cached_versions(package, downloads)?.find_map(|dir| release_files(package, &dir, keys))
}

pub fn kept_package_of(package: &Package, downloads: &Path) -> Option<PathBuf> {
    cached_versions(package, downloads)?.find(|folder| {
        let Ok(text) = fs::read_to_string(folder.join(package.manifest)) else {
            return false;
        };
        Manifest::parse_for(package, &text).is_ok_and(|m| {
            m.files.iter().all(|e| {
                fetch::sha256_of(&folder.join(&e.package_name))
                    .is_ok_and(|sum| sum.eq_ignore_ascii_case(&e.sha256))
            })
        })
    })
}

/// A version's three numbers, for ordering. The shared crate's `newer` compares two; this gives
/// the numbers so a list can be sorted with them.
fn version_numbers(version: &str) -> Option<[u64; 3]> {
    if !guesthouse_update_check::is_version(version) {
        return None;
    }
    let mut parts = version.trim().split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    Some([parts.next()?, parts.next()?, parts.next()?])
}

/// The files of a package folder, for the stick: every file in it, which must hold those the
/// guest needs, and none that is a private key. A folder from `GUESTHOUSE_DRIVER_DIR` is checked
/// the same way a fetched one is.
pub fn package_files(folder: &Path) -> Result<Vec<PathBuf>, String> {
    package_files_of(&WINDOWS, folder)
}

/// The same for any guest's package; the manifest is one of them when the guest is given it.
pub fn package_files_of(package: &Package, folder: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(folder)
        .map_err(|_| format!("The driver's files are not at {}. Build them first.", folder.display()))?;
    let files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| package.manifest_in_guest || p.file_name().is_some_and(|n| n != package.manifest))
        .collect();
    let names: Vec<String> =
        files.iter().filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
    let manifest = package.manifest_in_guest.then_some(package.manifest);
    for &needed in package.required.iter().chain(manifest.iter()) {
        if !names.iter().any(|n| n == needed) {
            return Err(format!("The driver's files at {} have no {needed}.", folder.display()));
        }
    }
    refuse_private_keys(names.iter().map(String::as_str))?;
    Ok(files)
}

#[cfg(test)]
mod tests;
