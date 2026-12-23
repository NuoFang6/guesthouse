// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the boot processor starts: the firmware in its flash, or a Linux kernel loaded for it.

use std::fs::{File, OpenOptions};
use std::ops::Range;
use std::path::Path;
use std::sync::Mutex;

use crate::arch::x86_64::{
    DirectLinuxBootInfo, X86AcpiConfig, clear_igvm_parameter_areas, load_direct_linux_bzimage_with_acpi,
};
use crate::devices::fw_cfg::{MAX_INITRD_BYTES, MAX_KERNEL_BYTES};
use crate::mem::GuestMemory;
use crate::os::{FileExt, open_nofollow};

/// A `--kernel` or `--initrd` file, kept open because the jail has no way to open it again.
struct BootFile {
    file: File,
    label: &'static str,
    max_bytes: usize,
}

impl BootFile {
    fn open(path: &Path, label: &'static str, max_bytes: usize) -> Result<Self, String> {
        let file = open_nofollow(OpenOptions::new().read(true), path)
            .map_err(|e| format!("open {label} {}: {e}", path.display()))?;
        let meta = file.metadata().map_err(|e| format!("stat {label} {}: {e}", path.display()))?;
        if !meta.file_type().is_file() {
            return Err(format!("{label} {} must be a regular file", path.display()));
        }
        Ok(Self { file, label, max_bytes })
    }

    fn read(&self) -> Result<Vec<u8>, String> {
        let label = self.label;
        // The length comes from the descriptor. statx, which metadata() uses, is refused in jail.
        let len = file_len(&self.file).map_err(|e| format!("stat {label}: {e}"))?;
        if len == 0 {
            return Err(format!("{label} is empty"));
        }
        if len > self.max_bytes as u64 {
            return Err(format!("{label} size {len} exceeds cap {}", self.max_bytes));
        }
        let mut buf = vec![0u8; len as usize];
        self.file.read_exact_at(&mut buf, 0).map_err(|e| format!("read {label}: {e}"))?;
        Ok(buf)
    }
}

fn file_len(mut file: &File) -> std::io::Result<u64> {
    std::io::Seek::seek(&mut file, std::io::SeekFrom::End(0))
}

/// Kernel, initrd and command line of a direct Linux boot. The running guest overwrites their
/// copies in RAM, so every reset loads them from their files again.
pub(crate) struct DirectLinuxBoot {
    kernel: BootFile,
    initrd: Option<BootFile>,
    cmdline: String,
    acpi: X86AcpiConfig,
}

impl DirectLinuxBoot {
    pub(crate) fn open(
        kernel: &Path,
        initrd: Option<&Path>,
        cmdline: &str,
        acpi: X86AcpiConfig,
    ) -> Result<Self, String> {
        Ok(Self {
            kernel: BootFile::open(kernel, "--kernel", MAX_KERNEL_BYTES)?,
            initrd: initrd.map(|p| BootFile::open(p, "--initrd", MAX_INITRD_BYTES)).transpose()?,
            cmdline: cmdline.to_owned(),
            acpi,
        })
    }

    fn load(&self, mem: &GuestMemory) -> Result<DirectLinuxBootInfo, String> {
        let kernel = self.kernel.read()?;
        let initrd = self.initrd.as_ref().map(BootFile::read).transpose()?;
        load_direct_linux_bzimage_with_acpi(mem, &kernel, initrd.as_deref(), &self.cmdline, &self.acpi)
    }
}

/// Where the boot processor starts.
pub(crate) enum X86Boot {
    /// The reset vector in the OVMF code flash.
    Ovmf {
        /// RAM it takes parameters from, which has to read as zero.
        parameter_areas: Vec<Range<u64>>,
    },
    Direct {
        linux: DirectLinuxBoot,
        info: Mutex<DirectLinuxBootInfo>,
    },
}

impl X86Boot {
    pub(crate) fn direct(linux: DirectLinuxBoot, mem: &GuestMemory) -> Result<Self, String> {
        let info = Mutex::new(linux.load(mem)?);
        Ok(Self::Direct { linux, info })
    }

    /// Put the boot payload back into guest RAM. Firmware lives in flash, and needs only the RAM
    /// clean that it reads parameters from.
    pub(crate) fn reload(&self, mem: &GuestMemory) -> Result<(), String> {
        match self {
            Self::Ovmf { parameter_areas } => clear_igvm_parameter_areas(mem, parameter_areas),
            Self::Direct { linux, info } => *info.lock().unwrap() = linux.load(mem)?,
        }
        Ok(())
    }
}
