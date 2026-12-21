// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! WHQL-signed VirtIO drivers from `virtio-win` for Windows 11 ARM64 guests: the network card's
//! (`NetKVM`) and the serial ports' (`vioser`), which the clipboard's port needs.
//!
//! Client Windows 11 ARM64 has no inbox driver for `virtio-net-pci`, `e1000e`, or QEMU's
//! `usb-net`, nor for `virtio-serial-pci`. Rather than downloading the entire 837 MiB `virtio-win`
//! ISO, [`VirtioDriver::fetch`] fetches only the files a driver's INF (`[SourceDisksFiles]` +
//! `CatalogFile`) needs from the pinned archive ISO using HTTP byte ranges, checks each file's exact
//! byte length and SHA-256 hash, and caches them under `Downloads/<folder>/<VERSION>/`. They go on
//! the install stick beside the graphics driver, and the first logon installs each with `pnputil`.
//!
//! A driver whose files are not pinned is fetched by nothing: the install goes on without it.

use super::fetch::{self, FetchError, Transport};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

pub const VERSION: &str = "0.1.302";
pub const ISO_URL: &str = "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/virtio-win-0.1.302-1/virtio-win-0.1.302.iso";

/// One file inside the pinned ISO, by its byte offset in the ISO, exact size, and SHA-256 checksum.
#[derive(Debug, Clone, Copy)]
pub struct PinnedFile {
    pub name: &'static str,
    pub offset: u64,
    pub size: u64,
    pub sha256: &'static str,
}

/// One driver of `virtio-win`'s, as the install fetches it and the guest installs it.
#[derive(Debug, Clone, Copy)]
pub struct VirtioDriver {
    /// What the driver is for, in the log's words.
    pub purpose: &'static str,
    /// Its folder under `Downloads`.
    pub folder: &'static str,
    /// The INF the first logon gives `pnputil`.
    pub inf: &'static str,
    /// Its files in the ISO. Empty for a driver nobody has read off the ISO and pinned yet.
    pub files: &'static [PinnedFile],
}

/// `NetKVM/w11/ARM64/` of `virtio-win-0.1.302.iso`.
pub const NETWORK: VirtioDriver = VirtioDriver {
    purpose: "network",
    folder: "windows-net-driver",
    inf: "netkvm.inf",
    files: &[
        PinnedFile {
            name: "netkvm.cat",
            offset: 488_486_912,
            size: 12_496,
            sha256: "c5fa8b6790e9c0dac8fd8848c617292230ecaba29a03cf1ad25bdf243970a722",
        },
        PinnedFile {
            name: "netkvm.inf",
            offset: 488_501_248,
            size: 18_828,
            sha256: "4b56c2e399c5b1943a1e8bae5b4907ca06ebc76053df5cfdc628bcf68fa371fd",
        },
        PinnedFile {
            name: "netkvm.sys",
            offset: 490_287_104,
            size: 200_344,
            sha256: "118e6c7cad6f09b406f2b58dc9592ccbe1e803e751e5577b66ac180dbeacaabb",
        },
        PinnedFile {
            name: "netkvmp.exe",
            offset: 504_950_784,
            size: 266_904,
            sha256: "6abd66a785e0edd00ce91c09b207d3e67f5567d32cadd44c7d3363a9b1381a37",
        },
    ],
};

/// `vioserial/w11/ARM64/` of the same ISO: `vioser.cat`, `vioser.inf` and `vioser.sys` (its
/// `vioser.pdb` is not needed).
pub const SERIAL: VirtioDriver = VirtioDriver {
    purpose: "serial port",
    folder: "windows-serial-driver",
    inf: "vioser.inf",
    files: &[
        PinnedFile {
            name: "vioser.cat",
            offset: 633_288_704,
            size: 12_074,
            sha256: "51df407a0f6906f4bf40fbf507e4c30fefdc5c37f1811ff7e4c5e43bdb515357",
        },
        PinnedFile {
            name: "vioser.inf",
            offset: 633_300_992,
            size: 2_623,
            sha256: "77403d33b3aec78dc3f9306c9efab1ef60329b532abcf94163c660a615763db2",
        },
        PinnedFile {
            name: "vioser.sys",
            offset: 634_447_872,
            size: 97_944,
            sha256: "7c651d1da18485d00f62669d546d52c02ea03b8fe299de96c5992915d6d126d0",
        },
    ],
};

/// Every driver a Windows install fetches and puts on the stick, in the order the guest installs them.
pub const DRIVERS: [VirtioDriver; 2] = [NETWORK, SERIAL];

impl VirtioDriver {
    /// Whether its files are known, and so whether it can be fetched at all.
    pub fn is_pinned(&self) -> bool {
        !self.files.is_empty()
    }

    fn cache_dir(&self, downloads: &Path) -> PathBuf {
        downloads.join(self.folder).join(VERSION)
    }

    /// Downloads and verifies the driver's pinned files into `downloads`, keeping those already there.
    pub fn fetch(&self, transport: &mut dyn Transport, downloads: &Path) -> Result<PathBuf, FetchError> {
        if !self.is_pinned() {
            return Err(FetchError {
                code: Some("not_pinned".into()),
                message: format!("the {} driver's files are not pinned yet", self.purpose),
            });
        }
        let folder = self.cache_dir(downloads);
        fs::create_dir_all(&folder)
            .map_err(|e| FetchError::new(format!("Cannot make {}: {e}", folder.display())))?;
        for file in self.files {
            let dest = folder.join(file.name);
            if has_valid_file(&dest, file) {
                continue;
            }
            let part = folder.join(format!("{}.part", file.name));
            let _ = fs::remove_file(&part);
            let write_result = (|| -> Result<(), FetchError> {
                let mut tmp = File::create(&part)
                    .map_err(|e| FetchError::new(format!("Cannot create {}: {e}", part.display())))?;
                transport.get_range(ISO_URL, file.offset, file.offset + file.size - 1, &mut tmp)?;
                Ok(())
            })();
            if let Err(err) = write_result {
                let _ = fs::remove_file(&part);
                return Err(err);
            }
            if !has_valid_file(&part, file) {
                let _ = fs::remove_file(&part);
                return Err(FetchError {
                    code: Some("checksum".into()),
                    message: format!("{} did not match its pinned size or checksum.", file.name),
                });
            }
            fs::rename(&part, &dest)
                .map_err(|e| FetchError::new(format!("Cannot keep {}: {e}", dest.display())))?;
        }
        Ok(folder)
    }

    /// The cached files, if the driver is pinned and every file matches its pinned hash.
    pub fn kept_files(&self, downloads: &Path) -> Option<Vec<PathBuf>> {
        if !self.is_pinned() {
            return None;
        }
        let folder = self.cache_dir(downloads);
        self.files
            .iter()
            .map(|file| Some(folder.join(file.name)).filter(|path| has_valid_file(path, file)))
            .collect()
    }
}

fn has_valid_file(path: &Path, file: &PinnedFile) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() != file.size {
        return false;
    }
    fetch::sha256_of(path).is_ok_and(|sum| sum.eq_ignore_ascii_case(file.sha256))
}

#[cfg(test)]
mod tests;
