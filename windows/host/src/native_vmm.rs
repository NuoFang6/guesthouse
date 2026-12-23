//! A machine on Guesthouse's own VMM, `guesthouse-vmm`, in place of Hyper-V: its command line, and what
//! of the machine's settings the VMM has nothing for on Windows yet. A machine is refused rather than
//! started without something its settings promise.
//!
//! `windows::native_vmm` starts it. Nothing here does, so it builds and is tested on every system.

use crate::machine::Guest;
use crate::record::{Record, files_disk};
use crate::settings::{BootSettings, GpuChoice};
use serde_json::json;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

/// The most processors the VMM has for a guest.
const MOST_PROCESSORS: u32 = 64;
/// How a VHDX begins ([MS-VHDX] 2.2.1).
const VHDX: &[u8] = b"vhdxfile";

/// What a guest starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// UEFI firmware, as raw images: its code, and the machine's own copy of its variables.
    Firmware { code: PathBuf, vars: PathBuf },
    /// A Linux kernel, without firmware.
    Kernel { kernel: PathBuf, initrd: PathBuf, append: String },
}

/// What the VMM is told beside a machine's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub start: Option<Start>,
    /// Where the VMM keeps what the guest writes on its serial port.
    pub console_log: PathBuf,
    /// The full name of the pipe the VMM is asked on while it runs, if it is to have one.
    pub control_pipe: Option<String>,
}

/// The VMM's command line for the machine `settings` and `record` describe, or everything that keeps the
/// VMM from running it, in words for the person.
pub fn command_line(
    settings: &BootSettings,
    record: &Record,
    launch: &Launch,
) -> Result<Vec<OsString>, String> {
    // A machine from this PC's partitions has no disk of its own.
    let disks = if settings.drive.is_some() { Vec::new() } else { disks(settings) };
    let mut missing = missing(settings, record);
    missing.extend(vhdx_refusal(&disks)?);
    let start = match &launch.start {
        Some(start) if missing.is_empty() => start,
        start => {
            if start.is_none() {
                missing.push("there is no firmware for it to start from".into());
            }
            return Err(format!(
                "Guesthouse's own VMM can't run this machine yet: {}. Turn off Native Backend on its Hardware \
                 page, and Hyper-V runs it as before.",
                missing.join("; ")
            ));
        }
    };
    let mut line = Vec::new();
    let mut push = |option: &str, value: OsString| line.extend([option.into(), value]);
    push("--guest", if record.guest == Guest::Windows { "windows" } else { "linux" }.into());
    push("--cpus", settings.processors.to_string().into());
    push("--memory-mb", settings.memory_mb.to_string().into());
    match start {
        Start::Firmware { code, vars } => {
            push("--code", code.into());
            push("--vars", vars.into());
        }
        Start::Kernel { kernel, initrd, append } => {
            push("--kernel", kernel.into());
            push("--initrd", initrd.into());
            push("--append", append.into());
        }
    }
    for (disk, read_only) in &disks {
        let path = disk.to_str().ok_or_else(|| format!("{} isn't written in Unicode.", disk.display()))?;
        push("--disk-spec", json!({"path": path, "read_only": read_only}).to_string().into());
    }
    push("--no-net", "1".into());
    push("--console-log", (&launch.console_log).into());
    if let Some(pipe) = &launch.control_pipe {
        push("--vmm-sock", pipe.into());
    }
    Ok(line)
}

/// What the machine is given that the VMM has nothing for on Windows, but its disk. Each goes from here
/// once the VMM has it.
fn missing(settings: &BootSettings, record: &Record) -> Vec<String> {
    let windows = record.guest == Guest::Windows;
    let too_many = format!("it has more than {MOST_PROCESSORS} processors");
    [
        (settings.drive.is_some(), "it starts from this PC's own partitions"),
        (!record.installed, "it isn't set up yet, which only Hyper-V can do"),
        (windows || record.desktop.is_some(), "its screen can't be shown"),
        (settings.gpu != GpuChoice::None, "it has a graphics card"),
        (settings.network, "it has a network"),
        (!settings.shares.is_empty(), "it shares folders of this PC's"),
        // A Linux guest has none on Hyper-V either, whatever its settings say.
        (windows && settings.tpm, "it has a TPM and Secure Boot"),
        (settings.nested_virtualization, "it may run virtual machines of its own"),
        (settings.processors > MOST_PROCESSORS, &too_many),
    ]
    .into_iter()
    .filter(|(there, _)| *there)
    .map(|(_, what)| what.to_owned())
    .collect()
}

/// The machine's own disk, and a Linux guest's files disk, which it only reads. That one's installer goes
/// too once it's set up, and until then the machine isn't started.
#[allow(clippy::disallowed_methods)] // the host's own file beside the machine's disk
fn disks(settings: &BootSettings) -> Vec<(PathBuf, bool)> {
    let files = Some(files_disk(&settings.disk)).filter(|files| files.is_file());
    [(settings.disk.clone(), false)].into_iter().chain(files.map(|files| (files, true))).collect()
}

/// The one check that keeps a VHDX from the VMM, which only reads raw images for now. Every machine the
/// app makes has one, so this goes once the VMM reads them: the command line has their paths already.
fn vhdx_refusal(disks: &[(PathBuf, bool)]) -> Result<Option<String>, String> {
    for (disk, _) in disks {
        if is_vhdx(disk)? {
            return Ok(Some("its disk is a VHDX".into()));
        }
    }
    Ok(None)
}

#[allow(clippy::disallowed_methods)] // the host's own file: only its first bytes are read
fn is_vhdx(disk: &Path) -> Result<bool, String> {
    let mut start = Vec::new();
    File::open(disk)
        .and_then(|file| file.take(VHDX.len() as u64).read_to_end(&mut start))
        .map_err(|error| format!("{}: {error}", disk.display()))?;
    Ok(start == VHDX)
}
