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
use std::path::PathBuf;

#[cfg(test)]
mod tests;

/// The most processors the VMM has for a guest.
const MOST_PROCESSORS: u32 = 64;
/// Whether a guest finds Hyper-V's own devices. They stay off for every guest, as what Windows gives a VMM
/// for them can leave a process that nobody can end. This is the one place that says so.
const HYPER_V: &str = "off";
/// Where a Linux guest's sshd listens on its network.
const SSH: u16 = 22;

/// What a guest starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// UEFI firmware, as raw images: its code, and the machine's own copy of its variables.
    Firmware { code: PathBuf, vars: PathBuf },
    /// A Linux kernel, without firmware.
    Kernel { kernel: PathBuf, initrd: PathBuf, append: String },
}

/// Where pipes are, for a VMM and those who open its pipes.
pub const PIPES: &str = r"\\.\pipe\";

/// The pipes of a running machine, by their full names. The VMM serves them all but the sound's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipes {
    /// Where it's asked how it does, and told what to do.
    pub control: String,
    /// The guest's picture, for the viewer.
    pub frames: String,
    /// The viewer's keyboard and pointer.
    pub input: String,
    /// Where the sound helper waits for the VMM.
    pub sound: String,
}

impl Pipes {
    /// Those of the machine called `name`, below `place`. With a new `tag` each time the VMM starts, nobody
    /// can have taken them, nor wait at one of an earlier start. All their names are made here, as a VMM in a
    /// container makes them in a place that others know by another name.
    pub fn new(place: &str, name: &str, tag: &str) -> Self {
        let pipe = |what| format!("{place}{name}-{what}-{tag}");
        Self { control: pipe("vmm"), frames: pipe("frames"), input: pipe("input"), sound: pipe("sound") }
    }

    /// What the VMM's command line has besides for those it serves.
    pub fn words(&self) -> [&str; 6] {
        ["--frame-sock", &self.frames, "--input-sock", &self.input, "--vmm-sock", &self.control]
    }

    /// What it has besides once the sound helper is there. A machine runs without sound if it isn't.
    pub fn sound_words(&self) -> [&str; 2] {
        ["--sound-sock", &self.sound]
    }

    /// The sound helper's command line. It gets no microphone, as nobody was asked for one.
    pub fn sound_helper_line<'a>(&'a self, name: &'a str) -> [&'a str; 5] {
        ["sound-helper", "--sock", &self.sound, "--name", name]
    }
}

/// What the VMM is told beside a machine's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub start: Option<Start>,
    /// Whether it gets no more rights than a user has.
    pub has_few_rights: bool,
    /// Where the VMM keeps what the guest writes on its serial port.
    pub console_log: PathBuf,
}

/// The VMM's command line for the machine `settings` and `record` describe, all but its [`Pipes`], or
/// everything that keeps the VMM from running it, in words for the person.
pub fn command_line(
    settings: &BootSettings,
    record: &Record,
    launch: &Launch,
) -> Result<Vec<OsString>, String> {
    let missing = missing(settings, record, launch);
    let start = match &launch.start {
        Some(start) if missing.is_empty() => start,
        _ => {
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
    push("--hyperv", HYPER_V.into());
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
    // A disk that is made on a snapshot says itself where that is.
    for (disk, read_only) in disks(settings) {
        let path = disk.to_str().ok_or_else(|| format!("{} isn't written in Unicode.", disk.display()))?;
        push("--disk-spec", json!({"path": path, "read_only": read_only}).to_string().into());
    }
    if settings.network {
        if let Some(address) = &record.mac {
            push("--mac", address.replace('-', ":").into());
        }
        for (here, there) in forwards(settings, record) {
            push("--hostfwd", format!("tcp:{here}:{there}").into());
        }
    } else {
        push("--no-net", "1".into());
    }
    // With a keyboard and a tablet on USB, which the viewer's go to.
    push("--xhci", "1".into());
    push("--console-log", (&launch.console_log).into());
    Ok(line)
}

/// What keeps the VMM from running the machine on Windows. Each goes from here once the VMM has it.
fn missing(settings: &BootSettings, record: &Record, launch: &Launch) -> Vec<String> {
    let too_many = format!("it has more than {MOST_PROCESSORS} processors");
    [
        (settings.drive.is_some(), "it starts from this PC's own partitions"),
        (!record.installed, "it isn't set up yet, which only Hyper-V can do"),
        (settings.gpu != GpuChoice::None, "it has a graphics card"),
        (settings.bridge.is_some(), "it's bridged onto a network of this PC's"),
        (!settings.shares.is_empty(), "it shares folders of this PC's"),
        (settings.remote_view, "other devices may view its screen"),
        // A Linux guest has none on Hyper-V either, whatever its settings say.
        (
            record.guest == Guest::Windows && settings.tpm,
            "it has a TPM, which would forget the keys that Windows keeps in it",
        ),
        (settings.nested_virtualization, "it may run virtual machines of its own"),
        (settings.processors > MOST_PROCESSORS, &too_many),
        (launch.start.is_none(), "the firmware that starts a machine, with Secure Boot, isn't there"),
        (
            !launch.has_few_rights,
            "it would run with all the rights that Guesthouse's service has on this PC, which a program that \
             breaks out of the guest would have then",
        ),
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

/// The ports of this PC that lead to one of the guest's. The VMM listens on them itself, on the loopback
/// alone. A Linux guest's SSH is one of them, as there is no Hyper-V socket to reach it on.
fn forwards(settings: &BootSettings, record: &Record) -> Vec<(u16, u16)> {
    let ssh = settings.ssh_port.filter(|_| record.guest == Guest::Linux).map(|port| (port, SSH));
    let others = settings.forwards.iter().map(|forward| (forward.host_port, forward.guest_port));
    ssh.into_iter().chain(others).collect()
}
