//! A machine on Guesthouse's own VMM, `guesthouse-vmm`, in place of Hyper-V: its command line, the files it's
//! let at and the network it needs, and what of the machine's settings the VMM has nothing for on Windows yet.
//! A machine is refused rather than started without something its settings promise.
//!
//! `windows::native_vmm` starts it. Nothing here does, so it builds and is tested on every system.

use crate::drive_setup::files::{knows_hyper_v_alone, setup_disk};
use crate::firmware_state::{Held, variables};
use crate::machine::Guest;
use crate::record::{Record, files_disk};
use crate::settings::{BootSettings, GpuChoice};
use crate::snapshots;
use guesthouse_hcs::schema::{PLAN9_PORT, PLAN9_WINDOWS_PORT};
use guesthouse_remote_view_core::ctl_wire::CHANNEL;
use serde_json::json;
use std::any::Any;
use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
mod tests;

/// The most processors the VMM has for a guest.
const MOST_PROCESSORS: u32 = 64;
/// The address that every guest has in the network that is its own, where nothing but its forwards leads.
pub const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
/// Where a Linux guest's sshd listens on its network.
const SSH: u16 = 22;

const HYPER_V_RUNS_IT: &str = "Turn off Native Backend on its Hardware page, and Hyper-V runs it as before.";

/// Which TPM a Windows guest has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tpm {
    /// The small one that is built into the VMM. Windows makes no keys in it.
    BuiltIn,
    /// The full one, which is a program of its own.
    Full,
}

/// How the name of a TPM's state ends.
pub const TPM_STATE: &str = "tpm";

/// Where the TPM of the machine with this disk keeps its state. That of its Hyper-V one is with the firmware's.
pub fn tpm_state(disk: &Path) -> PathBuf {
    disk.with_extension(TPM_STATE)
}

/// What a guest starts from. It's the same for every machine, and is where Windows lets every container read it,
/// as the VMM's own program has to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    Firmware(Firmware),
    /// A Linux kernel, without firmware.
    Kernel {
        kernel: PathBuf,
        initrd: PathBuf,
        append: String,
    },
}

/// The UEFI firmware, as raw images. It's one that leaves its variables to the VMM, as they would be the guest's
/// to change otherwise, with Secure Boot's keys among them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Firmware {
    pub code: PathBuf,
    /// The variables that a new machine begins with: none, and Secure Boot's keys.
    pub empty: PathBuf,
    pub with_keys: PathBuf,
}

impl Firmware {
    /// The one in `folder`, by the names that `windows/firmware/build.ps1` gives its files.
    pub fn in_folder(folder: &Path) -> Self {
        Self {
            code: folder.join("OVMF_CODE.fd"),
            empty: folder.join("OVMF_VARS.fd"),
            with_keys: folder.join("OVMF_VARS.secboot.fd"),
        }
    }

    /// The variables that a new machine begins with. A machine gets a copy of its own.
    pub fn first_variables(&self, guest: Guest) -> &Path {
        if has_secure_boot(guest) { &self.with_keys } else { &self.empty }
    }
}

/// Windows has Secure Boot, and Linux hasn't, as on Hyper-V.
fn has_secure_boot(guest: Guest) -> bool {
    guest == Guest::Windows
}

/// Whether the guest can't do without Hyper-V's own devices. Windows brings a driver along for the network card among
/// them and none for virtio's. Linux gets the one that keeps its clock right and the sockets that its shared folders
/// and SSH without a network are on, where this PC can give it those.
fn needs_hyper_vs_devices(guest: Guest) -> bool {
    guest == Guest::Windows
}

/// What this PC calls in the guest over a Hyper-V socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Called {
    /// SSH, from this port of this PC.
    Ssh(u16),
    /// Guesthouse's screen helper in Windows, from the service alone.
    Helper,
}

/// Windows always has the helper. Linux has SSH, but with a network that's one of the network's forwards instead, and
/// a guest that isn't set up yet has none.
pub fn called(settings: &BootSettings, record: &Record) -> Option<Called> {
    match record.guest {
        Guest::Windows => Some(Called::Helper),
        Guest::Linux => settings.ssh_port.filter(|_| !settings.network && record.installed).map(Called::Ssh),
    }
}

/// Where the guest looks for its shared folders, which is where Hyper-V has them for it.
pub fn share_port(guest: Guest) -> u32 {
    if guest == Guest::Windows { PLAN9_WINDOWS_PORT } else { PLAN9_PORT }
}

/// What a start holds of the folders that the machine shares. On Hyper-V they only stay where they are by it.
#[derive(Default)]
pub struct HeldShares {
    /// Each of the settings' folders, in their order, as the user who starts the machine opened it.
    pub folders: Vec<Box<dyn Any + Send>>,
    /// That user's token. Without one it's whoever runs this process.
    pub user: Option<Box<dyn Any + Send>>,
}

/// Where pipes are.
pub const PIPES: &str = r"\\.\pipe\";
/// Where a program in a container makes its own, which others open by another name.
pub const PIPES_INSIDE: &str = r"\\.\pipe\LOCAL\";
/// What a machine's pipes are called there, where no other machine's are.
const INSIDE: &str = "machine";
/// The guest's name for the port that its clipboard helper opens, the same with every VMM and host.
const CLIPBOARD_PORT: &str = "com.ruxn.guesthouse.clipboard";

/// The pipes of a running machine, by their full names. The VMM serves them all but the sound's
/// and the camera's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipes {
    /// Where it's asked how it does, and told what to do.
    pub control: String,
    /// The guest's picture, for the viewer.
    pub frames: String,
    /// The viewer's keyboard and pointer.
    pub input: String,
    /// The guest's serial port, where remoteman is asked and answers. All else that the guest says is read from
    /// its log.
    pub serial: String,
    /// Where the guest's sound goes, which the VMM's starter serves.
    pub sound: String,
    /// Where the camera's does.
    pub camera: String,
    /// The text that's copied and pasted between the viewer and a Linux guest ([`Self::clipboard_words`]).
    pub clipboard: String,
}

impl Pipes {
    /// Those of the machine called `name`, below `place`. With a new `tag` each time the VMM starts, nobody
    /// can have taken them, nor wait at one of an earlier start. All their names are made here, as a VMM in a
    /// container makes them in a place that others know by another name.
    pub fn new(place: &str, name: &str, tag: &str) -> Self {
        let pipe = |what| format!("{place}{name}-{what}-{tag}");
        Self {
            control: pipe("vmm"),
            frames: pipe("frames"),
            input: pipe("input"),
            serial: pipe("serial"),
            sound: pipe("sound"),
            camera: pipe("camera"),
            clipboard: pipe("clipboard"),
        }
    }

    /// The same for a VMM in a container, whose pipes are at `place`. Those of the sound and the camera aren't the
    /// VMM's, so they are where they always are.
    pub fn in_a_container(place: &str, name: &str, tag: &str) -> Self {
        let Self { sound, camera, .. } = Self::new(PIPES, name, tag);
        Self { sound, camera, ..Self::new(place, INSIDE, tag) }
    }

    /// What the VMM's command line has besides for those it serves.
    pub fn words(&self) -> [&str; 8] {
        [
            "--frame-sock",
            &self.frames,
            "--input-sock",
            &self.input,
            "--serial-sock",
            &self.serial,
            "--vmm-sock",
            &self.control,
        ]
    }

    /// Those, and what it has besides for each of the others that there is.
    pub fn all_words(&self, sound: bool, camera: bool, clipboard: bool) -> Vec<String> {
        let sound = sound.then(|| self.sound_words());
        let camera = camera.then(|| self.camera_words());
        let clipboard = clipboard.then(|| self.clipboard_words());
        let others = sound.into_iter().chain(camera).flatten();
        let named = self.words().into_iter().chain(others).map(str::to_owned);
        named.chain(clipboard.into_iter().flatten()).collect()
    }

    /// What it has besides once the sound's pipe is there. A machine has no sound card if it isn't.
    pub fn sound_words(&self) -> [&str; 2] {
        ["--sound-sock", &self.sound]
    }

    /// What it has besides for a Linux guest: a port of the name that the guest's clipboard helper looks for,
    /// as on a Linux host. Windows has no driver of its own for the device, so a Windows guest gets none.
    pub fn clipboard_words(&self) -> [String; 2] {
        ["--virtio-serial-port".into(), format!("{CLIPBOARD_PORT}={}", self.clipboard)]
    }

    /// What the VMM has besides once the camera's pipe is there.
    pub fn camera_words(&self) -> [&str; 2] {
        ["--camera-sock", &self.camera]
    }
}

/// What the VMM is told beside a machine's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub start: Option<Start>,
    /// Who has the firmware's variables and the TPM's state of the machine.
    pub held: Held,
    /// The one that made the state beside the machine's disk, or makes it for a new machine.
    pub tpm: Option<Tpm>,
    /// Whether this PC's Windows can give a guest Hyper-V's own devices.
    pub can_have_hyper_vs_devices: bool,
    /// Whether this PC can put a guest on a network of its own.
    pub can_bridge: bool,
    /// What this PC's Windows answers instead, if a guest on it can't run virtual machines of its own.
    pub no_nesting: Option<String>,
    /// Whether it's started in a jail, where it gets at the machine's files and nothing else.
    pub has_few_rights: bool,
    /// Where the VMM keeps what the guest writes on its serial port.
    pub console_log: PathBuf,
}

impl Launch {
    /// Whether this machine's guest gets them. Windows doesn't pass on what a guest with virtual machines of its own says
    /// to such a device, so that one runs without.
    pub fn gives_hyper_vs_devices(&self, settings: &BootSettings) -> bool {
        self.can_have_hyper_vs_devices && !settings.nested_virtualization
    }
}

/// What the VMM does with a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Reads,
    Changes,
}

/// What it takes to run a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Needs {
    /// The VMM's command line, all but its [`Pipes`], what its jail has it say, and the disk around a drive's
    /// partitions.
    pub line: Vec<OsString>,
    /// The machine's own files, all that the VMM is let at. They are made by the service, and are in the
    /// machine's folder, as it's the service that lets a guest's program at them, which may change any file.
    pub files: Vec<(PathBuf, Use)>,
    pub network: Option<GuestNetwork>,
    /// The state of the full TPM, which is another program beside the VMM. It's for that one alone, and so isn't
    /// among the files.
    pub tpm: Option<PathBuf>,
}

/// The guest's network, which another program beside the VMM is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestNetwork {
    /// Its card's address, which the VMM is told too.
    pub mac: [u8; 6],
    /// The adapter of this PC's that it's bridged onto. It has an address of its own there then, and no ports of
    /// this PC's.
    pub bridge: Option<String>,
    /// The ports of this PC that lead to one of the guest's.
    pub forwards: Vec<(u16, u16)>,
    /// Which of these ports other devices reach too, once the firewall lets them. The others are for this PC
    /// alone.
    pub for_others: Vec<u16>,
    /// Where those are listened on.
    pub listens_at: Ipv4Addr,
}

/// What the VMM needs to run the machine `settings` and `record` describe, or everything that keeps it from
/// that, in words for the person.
pub fn needs(settings: &BootSettings, record: &Record, launch: &Launch) -> Result<Needs, String> {
    let missing = missing(settings, record, launch);
    let start = match &launch.start {
        Some(start) if missing.is_empty() => start,
        _ => {
            let has_lost_its_tpm = has_a_tpm(settings, record) && launch.tpm.is_none();
            let instead = match launch.held {
                // Hyper-V has what it needs for it on the partitions, whoever ran it last.
                _ if settings.drive.is_some() => HYPER_V_RUNS_IT,
                Held::Own if !has_lost_its_tpm => {
                    "Hyper-V can't run it instead, as its firmware's settings aren't in a file of Hyper-V's."
                }
                Held::Own | Held::Lost => {
                    "Hyper-V can't run it instead. Going back to a snapshot from after its first start brings back \
                     what isn't there any more, or putting it beside the disk again."
                }
                Held::Nobody | Held::HyperV | Held::Unknown => HYPER_V_RUNS_IT,
            };
            return Err(format!(
                "Guesthouse's own VMM can't run this machine yet: {}. {instead}",
                missing.join("; ")
            ));
        }
    };
    let (mut line, mut files) = (Vec::new(), Vec::new());
    let mut push = |option: &str, value: OsString| line.extend([option.into(), value]);
    let mut lets_at = |file: &Path, how: Use| files.push((file.to_owned(), how));
    push("--guest", if record.guest == Guest::Windows { "windows" } else { "linux" }.into());
    push("--cpus", settings.processors.to_string().into());
    push("--memory-mb", settings.memory_mb.to_string().into());
    if settings.nested_virtualization {
        push("--nested", "1".into());
    }
    // Without it nothing sets the guest's clock after the PC slept, or after a pause.
    push("--hyperv", if launch.gives_hyper_vs_devices(settings) { "on" } else { "off" }.into());
    // It runs no guest if it finds that anything of its jail is missing.
    push("--require-sandbox", "1".into());
    match start {
        Start::Firmware(firmware) => {
            let variables = variables(&settings.disk);
            push("--code", (&firmware.code).into());
            push("--uefi-vars", (&variables).into());
            push("--secure-boot", if has_secure_boot(record.guest) { "1" } else { "0" }.into());
            // The first disk before any other. If that doesn't start, the firmware still looks for a loader on the
            // rest, so what starts a Linux guest's installer is taken off its files disk once the guest is set up.
            push("--boot-order", "hd,cd".into());
            lets_at(&variables, Use::Changes);
        }
        Start::Kernel { kernel, initrd, append } => {
            push("--kernel", kernel.into());
            push("--initrd", initrd.into());
            push("--append", append.into());
        }
    }
    // A disk that is made on a snapshot says itself where that is. The VMM is let at the one that it's known to
    // be made on, whatever it says, as a guest that took a VMM over can have written that.
    if settings.drive.is_none() {
        for snapshot in snapshots::chain(&settings.disk)? {
            lets_at(&snapshot, Use::Reads);
        }
    }
    for (disk, read_only) in disks(settings, record) {
        lets_at(&disk, if read_only { Use::Reads } else { Use::Changes });
        let path = disk.to_str().ok_or_else(|| format!("{} isn't written in Unicode.", disk.display()))?;
        let mut spec = json!({"path": path, "read_only": read_only});
        if record.guest == Guest::Windows {
            // It has no driver for the virtio disk that the VMM makes of one that doesn't say.
            spec["controller"] = "nvme".into();
        }
        push("--disk-spec", spec.to_string().into());
    }
    if let Some(installer) = record.installer.as_ref().filter(|_| !record.installed) {
        push("--cdrom", installer.into());
        lets_at(installer, Use::Reads);
    }
    let tpm = launch.tpm.filter(|_| has_a_tpm(settings, record)).map(|tpm| (tpm, tpm_state(&settings.disk)));
    if let Some((Tpm::BuiltIn, state)) = &tpm {
        push("--tpm-builtin", "1".into());
        push("--tpm-state", state.into());
        lets_at(state, Use::Changes);
    }
    let tpm = tpm.and_then(|(tpm, state)| (tpm == Tpm::Full).then_some(state));
    let network = if settings.network {
        let written = record.mac.as_deref().unwrap_or_default();
        let mac = address(written)
            .ok_or_else(|| format!("{written:?} isn't an address that a network card can have."))?;
        push("--mac", written.replace('-', ":").into());
        if needs_hyper_vs_devices(record.guest) {
            push("--net-card", "hyperv".into());
        }
        let is_shared = settings.bridge.is_none();
        let for_others = settings.forwards.iter().filter(|_| is_shared).map(|forward| forward.host_port);
        Some(GuestNetwork {
            mac,
            bridge: settings.bridge.clone(),
            forwards: if is_shared { forwards(settings, record) } else { Vec::new() },
            for_others: for_others.collect(),
            listens_at: Ipv4Addr::UNSPECIFIED,
        })
    } else {
        push("--no-net", "1".into());
        None
    };
    // With a keyboard and a tablet on USB, which the viewer's go to.
    push("--xhci", "1".into());
    push("--console-log", (&launch.console_log).into());
    // What remoteman answers is for whoever asked, on the serial port, and isn't kept.
    push("--console-log-leave-out", CHANNEL.into());
    lets_at(&launch.console_log, Use::Changes);
    if let Some((file, _)) = files.iter().find(|(file, _)| !is_beside(file, &settings.disk)) {
        return Err(format!("{} isn't in the machine's folder, so the VMM isn't let at it.", file.display()));
    }
    Ok(Needs { line, files, network, tpm })
}

/// A Linux guest has none on Hyper-V either, whatever its settings say.
pub fn has_a_tpm(settings: &BootSettings, record: &Record) -> bool {
    record.guest == Guest::Windows && settings.tpm
}

/// Whether `file` is in the folder that `disk` is in, or in one there.
fn is_beside(file: &Path, disk: &Path) -> bool {
    let inside = disk.parent().and_then(|folder| file.strip_prefix(folder).ok());
    inside.is_some_and(|inside| inside.components().all(|part| matches!(part, Component::Normal(_))))
}

/// A network card's address, of six bytes with a dash between each two.
fn address(written: &str) -> Option<[u8; 6]> {
    let bytes = written.split('-').map(|byte| u8::from_str_radix(byte, 16));
    bytes.collect::<Result<Vec<u8>, _>>().ok()?.try_into().ok()
}

/// What keeps the VMM from running the machine on Windows. Each goes from here once the VMM has it.
pub(crate) fn missing(settings: &BootSettings, record: &Record, launch: &Launch) -> Vec<String> {
    let too_many = format!("it has more than {MOST_PROCESSORS} processors");
    let has_firmware = matches!(launch.start, Some(Start::Firmware(_)));
    let nested = settings.nested_virtualization;
    let no_nesting = format!(
        "it may run virtual machines of its own, which Windows Hypervisor Platform doesn't offer on this PC: {}",
        launch.no_nesting.as_deref().unwrap_or_default()
    );
    [
        (
            settings.drive.is_some() && is_there(&setup_disk(&settings.disk)),
            "its next start sets up the system on this PC's own partitions, which only Hyper-V does",
        ),
        (
            settings.drive.is_some() && knows_hyper_v_alone(&settings.disk),
            "its system wasn't set up to its end by this Guesthouse, and may show no desktop here: set it up on \
             Hyper-V, or remove Guesthouse from it there, first",
        ),
        (
            launch.held == Held::HyperV,
            "it has run on Hyper-V, which has its firmware's settings and its TPM in a file that only Hyper-V reads",
        ),
        (
            has_firmware && matches!(launch.held, Held::Lost | Held::Unknown),
            "the file with its firmware's settings isn't beside its disk, and it isn't started with new ones \
             unless it never ran",
        ),
        (
            is_setting_up(record) && (record.installer.is_none() || !has_files_disk(settings)),
            "it isn't set up yet, and its installer isn't there",
        ),
        (settings.gpu != GpuChoice::None, "it has a graphics card"),
        (settings.bridge.is_some() && !launch.can_bridge, "it's bridged onto a network of this PC's"),
        // No new one takes the place of the one with Windows' keys. That of Hyper-V is named above.
        (
            has_a_tpm(settings, record) && launch.tpm.is_none() && launch.held != Held::HyperV,
            "it has a TPM, which would forget the keys that Windows keeps in it",
        ),
        (
            needs_hyper_vs_devices(record.guest) && !launch.can_have_hyper_vs_devices,
            "this version of Windows is too old to give it Hyper-V's network card and clock, which Windows needs \
             there",
        ),
        (
            !settings.shares.is_empty() && !launch.can_have_hyper_vs_devices,
            "this version of Windows is too old to give it Hyper-V's sockets, which its shared folders need",
        ),
        // Windows' guest is refused for more than its folders, below.
        (
            nested
                && launch.no_nesting.is_none()
                && !settings.shares.is_empty()
                && launch.can_have_hyper_vs_devices
                && !needs_hyper_vs_devices(record.guest),
            "it may run virtual machines of its own, and then it has no Hyper-V sockets, which its shared folders \
             need",
        ),
        (nested && launch.no_nesting.is_some(), &no_nesting),
        (
            nested && launch.no_nesting.is_none() && needs_hyper_vs_devices(record.guest),
            "it may run virtual machines of its own, and Windows Hypervisor Platform then gives a guest neither \
             Hyper-V's network card nor its clock, which Windows needs there",
        ),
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

/// What of a machine's settings the VMM has nothing for, in words for whoever chooses them. The rest of what a start
/// needs isn't there yet or can change, and is said at the start.
///
/// The last three are this PC's, as in [`Launch`].
pub fn lacks_for(
    settings: &BootSettings,
    guest: Guest,
    can_have_hyper_vs_devices: bool,
    can_bridge: bool,
    no_nesting: Option<String>,
) -> Vec<String> {
    let nowhere = PathBuf::new;
    let everything_else = Launch {
        start: Some(Start::Kernel { kernel: nowhere(), initrd: nowhere(), append: String::new() }),
        held: Held::Nobody,
        tpm: Some(Tpm::Full),
        can_have_hyper_vs_devices,
        can_bridge,
        no_nesting,
        has_few_rights: true,
        console_log: nowhere(),
    };
    missing(settings, &Record { guest, installed: true, ..Record::default() }, &everything_else)
}

/// The machine's own disk, and a Linux guest's files disk, which it only reads. That one is the first until the
/// guest is set up, as the machine starts from the first, and what starts the installer is on it. Each installer
/// takes the largest disk for the machine's own. A machine that starts from a drive's partitions has neither, and gets
/// the disk around those by handles.
fn disks(settings: &BootSettings, record: &Record) -> Vec<(PathBuf, bool)> {
    if settings.drive.is_some() {
        return Vec::new();
    }
    let mut disks = vec![(settings.disk.clone(), false)];
    if has_files_disk(settings) {
        let place = if is_setting_up(record) { 0 } else { 1 };
        disks.insert(place, (files_disk(&settings.disk), true));
    }
    disks
}

fn has_files_disk(settings: &BootSettings) -> bool {
    is_there(&files_disk(&settings.disk))
}

#[allow(clippy::disallowed_methods)] // the host's own files beside the machine's disk
fn is_there(file: &Path) -> bool {
    file.is_file()
}

/// Whether this start is for a Linux guest's installer, which turns the machine off when it's done.
pub fn is_setting_up(record: &Record) -> bool {
    record.guest == Guest::Linux && !record.installed
}

/// The ports of this PC that lead to one of the guest's. They are listened on for the guest's network. With a
/// network, a Linux guest's SSH is one of them, and stays on the loopback. Without one it's reached by a Hyper-V
/// socket: see [`called`].
fn forwards(settings: &BootSettings, record: &Record) -> Vec<(u16, u16)> {
    let ssh = settings.ssh_port.filter(|_| record.guest == Guest::Linux).map(|port| (port, SSH));
    let others = settings.forwards.iter().map(|forward| (forward.host_port, forward.guest_port));
    ssh.into_iter().chain(others).collect()
}
