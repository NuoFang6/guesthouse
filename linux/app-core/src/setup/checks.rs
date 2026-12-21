//! Looks at this PC. Nothing here changes anything.

use super::access::{check_jail, check_render_nodes};
use super::cards::{Card, Support, amd_support, card_in_use, find_cards, nvidia_card_at};
use crate::context::Context;
use crate::gpu_maker::GpuMaker;
use crate::host::{RamOffer, free_gib, host_use, total_ram};
use crate::iso::any_iso_maker;
use crate::library::INSTALL_ROOM_GIB;
use crate::linux::amd::amd_cards;
use crate::linux::driver_versions::{branch_refusal, branch_refusal_among, untested_warning};
use crate::machine::{Kind, MIN_RAM_GIB, Machine, load_all};
use crate::setup::intel::{intel_cards_on_i915, supported_intel_cards, xe_force_probe};
use crate::setup::swtpm_profile::check_swtpm_profile;
use crate::usb::sysfs_text;
use crate::vm_args::on_path;
use guesthouse_backend_nvidia::profile::{BRANCHES, host_version_tested, tested_hosts};
use rustix::fs::{Access, access};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TOOLS: [&str; 4] = ["7z", "genisoimage", "qemu-img", "swtpm"];
/// `nvidia-smi` gives the card's clocks to the record builder.
const NVIDIA_TOOL: &str = "nvidia-smi";
/// What an Ubuntu guest's install takes, beyond what any machine does.
const UBUNTU_TOOLS: [&str; 6] = ["isoinfo", "genisoimage", "openssl", "ssh-keygen", "setarch", "bwrap"];
const ISO_TOOL: &str = "genisoimage";
const FIRMWARE: &str = "OVMF firmware";
/// How each system installs a package, in the order `TOOL_PACKAGES` names them.
const INSTALL_COMMANDS: [&str; 3] =
    ["On Fedora: sudo dnf install", "On Debian or Ubuntu: sudo apt install", "On Arch: sudo pacman -S"];
/// The package each of those systems has a tool in.
const TOOL_PACKAGES: [(&str, [&str; INSTALL_COMMANDS.len()]); 5] = [
    ("7z", ["7zip", "7zip", "7zip"]),
    (ISO_TOOL, ["genisoimage", "genisoimage", "cdrtools"]),
    ("qemu-img", ["qemu-img", "qemu-utils", "qemu-img"]),
    ("swtpm", ["swtpm", "swtpm", "swtpm"]),
    (FIRMWARE, ["edk2-ovmf", "ovmf", "edk2-ovmf"]),
];
const UBUNTU_TOOLS_FIX: &str = "On Fedora: sudo dnf install genisoimage openssl openssh-clients bubblewrap. On \
                                Debian or Ubuntu: sudo apt install genisoimage openssl openssh-client bubblewrap. \
                                On Arch: sudo pacman -S cdrtools openssl openssh bubblewrap.";
const BUILD_FIX: &str = "qemu/README.md in Guesthouse's source says how to build it.";
const QEMU_LIBRARIES_FIX: &str = "On Fedora: sudo dnf install pixman libslirp libfdt libusb1 pipewire-libs. On \
                                  Debian or Ubuntu: sudo apt install libpixman-1-0 libslirp0 libfdt1 libusb-1.0-0 \
                                  libpipewire-0.3-0. On Arch: sudo pacman -S pixman libslirp dtc libusb pipewire.";
const BRANCH_FIX: &str = "GPU machines stay off until the branches match. Plain VMs still run.";
const CARD_FIX: &str = "GPU-PV needs an NVIDIA RTX 50, 40, 30 or 20 series or GTX 16 series card on the open \
                        kernel modules, or an AMD card from the RX 5000 series on, or RDNA2 or newer graphics in a \
                        Ryzen, on amdgpu.";
/// For a PC with no card of any maker GPU-PV runs on.
const NO_CARD_FIX: &str = "GPU-PV needs an NVIDIA RTX 50, 40, 30 or 20 series or GTX 16 series card on the open \
                           kernel modules, an AMD card from the RX 5000 series on, or RDNA2 or newer graphics in a \
                           Ryzen, on amdgpu, or as an experiment, an Intel Arc B580 or Arc 140V on xe.";
const EXPERIMENTAL_FIX: &str =
    "Nobody has run Windows on this card yet. Others on the same chip work, so it likely does too.";
const AMD_UNSUPPORTED_FIX: &str = "Windows on AMD needs an RDNA card: the RX 5000 series and newer, or RDNA2 or \
                                   newer graphics in a Ryzen. Older cards like Polaris and Vega aren't handled.";
/// What setup does on a PC whose only cards are AMD's: nothing, as that driver comes with a machine.
pub const AMD_NEEDS_NO_SETUP: &str = "This PC's card is AMD's, and it needs no setup. AMD's driver is asked for \
                                      when you make a Windows machine.";
/// What setup does on a PC whose only card GPU-PV runs on is Intel's: nothing, as with AMD's.
pub const INTEL_NEEDS_NO_SETUP: &str = "This PC's card is Intel's, and it needs no setup. Windows with GPU-PV runs \
                                        on it is experimental. Intel's \
                                        driver is asked for when you make a Windows machine.";
/// Linux drivers Windows has run on, newest first, to name to a person. `host_version_tested` has the rule.
pub const TESTED_DRIVERS: [&str; 2] = ["620.70.06", "615.78.08"];
/// What setup keeps of the installer, and room to swap it for a new copy.
pub const DRIVER_ROOM_GIB: u64 = 4;
/// What a new Windows machine gets by default.
pub const WANTED_RAM_GIB: u64 = 16;
const QEMU_CHECK_SECONDS: &str = "10";
const MOST_QEMU_WORDS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Ok,
    Warning,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub title: String,
    pub state: CheckState,
    pub text: String,
    pub fix: String,
    /// Whose GPU the check is about. A failed check about the PC stops both makers' cards.
    pub part: Part,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Pc,
    Nvidia,
    Amd,
    Intel,
}

/// Which makers' cards a GPU machine can run on, as far as the checks can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpuVerdict {
    pub nvidia: bool,
    pub amd: bool,
    pub intel: bool,
}

impl GpuVerdict {
    pub fn any(self) -> bool {
        self.nvidia || self.amd || self.intel
    }
}

/// A maker's cards can run a GPU machine when the PC has one, and nothing about them or the PC failed.
pub fn gpu_verdict(checks: &[Check]) -> GpuVerdict {
    let fine = |part| {
        checks.iter().filter(|check| check.part == part).all(|check| check.state != CheckState::Failed)
    };
    let found = |part| checks.iter().any(|check| check.part == part);
    let pc = fine(Part::Pc);
    GpuVerdict {
        nvidia: pc && found(Part::Nvidia) && fine(Part::Nvidia),
        amd: pc && found(Part::Amd) && fine(Part::Amd),
        intel: pc && found(Part::Intel) && fine(Part::Intel),
    }
}

impl Check {
    pub(super) fn new(
        title: &str,
        state: CheckState,
        text: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self { title: title.to_owned(), state, text: text.into(), fix: fix.into(), part: Part::Pc }
    }

    pub(super) fn ok(title: &str, text: impl Into<String>) -> Self {
        Self::new(title, CheckState::Ok, text, "")
    }

    pub(super) fn about(self, part: Part) -> Self {
        Self { part, ..self }
    }
}

/// The card GPU machines run on, or if setup's choice can't be told, the one it would choose now.
/// Start checks say when setup's choice can't be told.
fn card_judged(context: &Context) -> Option<Card> {
    card_in_use(context).or_else(|| find_cards(context).into_iter().next())
}

/// A check for each maker's card this PC has, or one failure if it has none. Intel's cards are only
/// looked at on a PC with neither NVIDIA's nor AMD's, as they are experimental, and a PC that has
/// one of those runs on it.
fn check_cards(context: &Context) -> Vec<Check> {
    let checks: Vec<Check> = [check_card(context), check_amd_card(context)].into_iter().flatten().collect();
    if !checks.is_empty() {
        return checks;
    }
    match check_intel_card(context) {
        Some(intel) => vec![intel],
        None => {
            let text = "No NVIDIA, AMD or Intel card was found.";
            vec![Check::new("Graphics card", CheckState::Failed, text, NO_CARD_FIX)]
        }
    }
}

/// The first Intel card the Intel daemon is written for. It's a warning, not a failure: Windows sets
/// up and starts on it, and only one card has been tried.
fn check_intel_card(context: &Context) -> Option<Check> {
    const TITLE: &str = "Intel card";
    let Some(card) = supported_intel_cards(context).into_iter().next() else {
        return check_intel_card_on_i915(context);
    };
    let check = Check::new(
        TITLE,
        CheckState::Warning,
        format!("{} at {}. Experimental.", card.name, card.pci),
        "The card draws Windows' desktop on an Arc B580, and other cards are untried. Work on the card can \
         hang or reset it, which can freeze a Linux desktop on the same card. Intel's driver is asked for \
         when you make the machine.",
    );
    Some(check.about(Part::Intel))
}

/// An Intel card of a generation the daemon knows, on i915, which takes Alchemist, Meteor Lake and
/// Arrow Lake by default. xe takes it only when the kernel is told to. It fails, as nothing can run
/// on it as it is, and the fix says how.
fn check_intel_card_on_i915(context: &Context) -> Option<Check> {
    const TITLE: &str = "Intel card";
    let (card, generation) = intel_cards_on_i915(context).into_iter().next()?;
    let check = Check::new(
        TITLE,
        CheckState::Failed,
        format!(
            "{} at {}, {}, is on the i915 driver. Guesthouse needs xe.",
            card.name, card.pci, generation.name
        ),
        format!(
            "xe takes this card only when the kernel is told to. Add {} to the kernel's command line and \
             restart. xe on this card is newer than i915 and less tried.",
            xe_force_probe(card.device)
        ),
    );
    Some(check.about(Part::Intel))
}

fn check_card(context: &Context) -> Option<Check> {
    Some(judge_card(context, &card_judged(context)?).about(Part::Nvidia))
}

fn judge_card(context: &Context, card: &Card) -> Check {
    const TITLE: &str = "NVIDIA card";
    // With one card the name says which. With more the address does.
    let name = if find_cards(context).len() > 1 {
        format!("{} at {}", card.name, card.pci)
    } else {
        card.name.clone()
    };
    match card.support {
        Support::Tested => Check::ok(TITLE, format!("{name}. Tested.")),
        Support::Experimental => Check::new(
            TITLE,
            CheckState::Warning,
            format!("{name} ({}). Experimental.", card.chip),
            EXPERIMENTAL_FIX,
        ),
        Support::Unsupported => {
            Check::new(TITLE, CheckState::Failed, format!("{name}. Not supported."), CARD_FIX)
        }
    }
}

/// The best of this PC's AMD cards, as a Windows machine can run on any of them.
fn check_amd_card(context: &Context) -> Option<Check> {
    const TITLE: &str = "AMD card";
    let cards = amd_cards(context);
    let (card, support) =
        cards.iter().map(|card| (card, amd_support(context, card))).min_by_key(|(_, support)| *support)?;
    let name = if cards.len() > 1 { format!("{} at {}", card.name, card.pci) } else { card.name.clone() };
    let check = match support {
        Support::Tested => Check::new(
            TITLE,
            CheckState::Ok,
            format!("{name}. Tested."),
            "AMD's driver is asked for when you make the machine.",
        ),
        Support::Experimental => Check::new(
            TITLE,
            CheckState::Warning,
            format!("{name}. Experimental."),
            format!("{EXPERIMENTAL_FIX} AMD's driver is asked for when you make the machine."),
        ),
        Support::Unsupported => {
            Check::new(TITLE, CheckState::Failed, format!("{name}. Not supported."), AMD_UNSUPPORTED_FIX)
        }
    };
    Some(check.about(Part::Amd))
}

/// Says if the card GPU machines run on is only experimental.
pub fn card_warning(context: &Context) -> Option<String> {
    card_judged(context).and_then(experimental_warning)
}

fn experimental_warning(card: Card) -> Option<String> {
    (card.support == Support::Experimental)
        .then(|| format!("{} is experimental. {EXPERIMENTAL_FIX}", card.name))
}

/// The same for this machine's card: the NVIDIA card it was given, or setup's. Nothing for a machine
/// on another maker's card.
pub fn machine_card_warning(context: &Context, machine: &Machine) -> Option<String> {
    if machine.windows_maker() != Some(GpuMaker::Nvidia) {
        return None;
    }
    let card = match machine.windows_card_address() {
        Some(pci) => nvidia_card_at(context, pci),
        None => card_judged(context),
    };
    card.and_then(experimental_warning)
}

/// What a person should hear before a VM on the GPU starts.
pub fn gpu_warning(context: &Context) -> Option<String> {
    let warnings: Vec<String> =
        [card_warning(context), driver_warning(context)].into_iter().flatten().collect();
    (!warnings.is_empty()).then(|| warnings.join(" "))
}

/// What a person should hear before this machine starts: only a Windows machine on an NVIDIA card is
/// about its card and NVIDIA's driver.
pub fn machine_gpu_warning(context: &Context, machine: &Machine) -> Option<String> {
    if machine.windows_maker() != Some(GpuMaker::Nvidia) {
        return None;
    }
    let warnings: Vec<String> =
        [machine_card_warning(context, machine), driver_warning(context)].into_iter().flatten().collect();
    (!warnings.is_empty()).then(|| warnings.join(" "))
}

/// Says if the host's driver isn't the one this was tested on.
pub fn driver_warning(context: &Context) -> Option<String> {
    let version = sysfs_text(&context.driver_version_file);
    if version.is_empty() {
        return Some("The NVIDIA driver does not seem to be loaded on this PC.".to_owned());
    }
    (!host_version_tested(&version)).then(|| {
        format!(
            "This PC has NVIDIA driver {version}, and the VM was tested on {}. The guest's graphics depend \
             on the driver's version, so they may not work.",
            tested_hosts()
        )
    })
}

/// Only a PC with an NVIDIA card is asked about NVIDIA's driver and tool.
fn nvidia_checks(context: &Context) -> Vec<Check> {
    if find_cards(context).is_empty() {
        return Vec::new();
    }
    let mut checks = vec![check_host_driver(context)];
    if !tool_here(NVIDIA_TOOL) {
        let text = format!("{NVIDIA_TOOL} is missing.");
        checks.push(Check::new("NVIDIA tool", CheckState::Failed, text, "It comes with NVIDIA's driver."));
    }
    checks.into_iter().map(|check| check.about(Part::Nvidia)).collect()
}

fn check_host_driver(context: &Context) -> Check {
    const TITLE: &str = "Host NVIDIA driver";
    let version = sysfs_text(&context.driver_version_file);
    if version.is_empty() {
        let fix = format!("Install NVIDIA's driver {} for Linux and start this PC again.", TESTED_DRIVERS[0]);
        return Check::new(TITLE, CheckState::Failed, "The NVIDIA driver is not loaded.", fix);
    }
    if host_version_tested(&version) {
        return Check::ok(TITLE, format!("{version}. Tested."));
    }
    let tested = tested_hosts();
    Check::new(
        TITLE,
        CheckState::Warning,
        format!("{version}, and this was tested on {tested}."),
        format!(
            "The guest's graphics depend on the driver's version. Install {} if they fail.",
            TESTED_DRIVERS[0]
        ),
    )
}

fn check_kvm(context: &Context) -> Check {
    const TITLE: &str = "Virtualization";
    let kvm = context.kvm.display();
    if !context.kvm.exists() {
        let fix = "Turn on SVM or VT-x in this PC's firmware settings.";
        return Check::new(TITLE, CheckState::Failed, format!("{kvm} does not exist."), fix);
    }
    if access(&context.kvm, Access::READ_OK | Access::WRITE_OK).is_err() {
        let fix = "Run sudo usermod -aG kvm $USER, then log in again.";
        return Check::new(TITLE, CheckState::Failed, format!("This user cannot open {kvm}."), fix);
    }
    Check::ok(TITLE, format!("{kvm} can be opened."))
}

/// The daemon hands a guest's memory to an AMD card through this device, pinned once. Without it the
/// card still gets the memory, by its address, and every submission pays for all of it. So this never
/// fails a PC, and a PC with no AMD card isn't asked.
fn check_amd_memory(context: &Context) -> Option<Check> {
    const TITLE: &str = "AMD card's guest memory";
    const SLOWER: &str = "Windows on the AMD card works without it, only slower.";
    // So that a guest's largest buffers aren't refused.
    const WANTED_LIMIT_MIB: u64 = 16384;
    if amd_cards(context).is_empty() {
        return None;
    }
    let device = context.udmabuf.display();
    if !context.udmabuf.exists() {
        let fix = format!("Load the kernel's udmabuf module. {SLOWER}");
        return Some(Check::new(TITLE, CheckState::Warning, format!("{device} does not exist."), fix));
    }
    if access(&context.udmabuf, Access::READ_OK | Access::WRITE_OK).is_err() {
        let fix = format!(
            "It usually belongs to the kvm group: run sudo usermod -aG kvm $USER, then log in again. {SLOWER}"
        );
        return Some(Check::new(TITLE, CheckState::Warning, format!("This user cannot open {device}."), fix));
    }
    let limit =
        fs::read_to_string(&context.udmabuf_limit).ok().and_then(|text| text.trim().parse::<u64>().ok());
    if let Some(limit) = limit.filter(|limit| *limit < WANTED_LIMIT_MIB) {
        let setting = context.udmabuf_limit.display();
        let fix = format!(
            "Larger buffers go to the card the slow way, which costs the daemon more CPU. Raise it with \
             echo {WANTED_LIMIT_MIB} | sudo tee {setting}, and keep it with \
             udmabuf.size_limit_mb={WANTED_LIMIT_MIB} on the kernel's command line."
        );
        let text = format!("{device} makes buffers of at most {limit} MiB.");
        return Some(Check::new(TITLE, CheckState::Warning, text, fix));
    }
    Some(Check::ok(TITLE, format!("{device} can be opened.")))
}

fn check_qemu(context: &Context) -> Check {
    const TITLE: &str = "Patched QEMU";
    let qemu = &context.paths.qemu;
    let shown = qemu.display();
    if access(qemu, Access::EXEC_OK).is_err() {
        return Check::new(TITLE, CheckState::Failed, format!("{shown} is missing."), BUILD_FIX);
    }
    let said = Command::new("timeout")
        .arg(QEMU_CHECK_SECONDS)
        .arg(qemu)
        .arg("-version")
        .stdin(Stdio::null())
        .output();
    let said = match said {
        Ok(said) => said,
        Err(error) => {
            return Check::new(
                TITLE,
                CheckState::Failed,
                format!("{shown} did not run: {error}"),
                QEMU_LIBRARIES_FIX,
            );
        }
    };
    if said.status.success() {
        return Check::ok(TITLE, shown.to_string());
    }
    let error = String::from_utf8_lossy(&said.stderr);
    let error = error.trim();
    let start = error.char_indices().rev().nth(MOST_QEMU_WORDS - 1).map_or(0, |found| found.0);
    let text = if error.is_empty() { format!("{shown} did not run.") } else { error[start..].to_owned() };
    Check::new(TITLE, CheckState::Failed, text, QEMU_LIBRARIES_FIX)
}

fn check_tools(context: &Context, tools: &[&str]) -> Check {
    const TITLE: &str = "Tools";
    let mut missing: Vec<&str> = tools.iter().copied().filter(|tool| !tool_here(tool)).collect();
    let firmware = &context.paths.firmware;
    if ![&firmware.vars, &firmware.vars_secure, &firmware.code, &firmware.code_secure]
        .iter()
        .all(|path| path.exists())
    {
        missing.push(FIRMWARE);
    }
    if !missing.is_empty() {
        let text = format!("Missing: {}.", missing.join(", "));
        return Check::new(TITLE, CheckState::Failed, text, tools_fix(&missing));
    }
    Check::ok(TITLE, format!("{} and the OVMF firmware are here.", tools.join(", ")))
}

/// Names packages only for what is missing. A tool that is here can come from another package than
/// the one named, and installing that one too can take the first away, with all that needs it.
fn tools_fix(missing: &[&str]) -> String {
    let wanted: Vec<_> = TOOL_PACKAGES
        .iter()
        .filter(|(tool, _)| missing.contains(tool))
        .map(|(_, packages)| packages)
        .collect();
    if wanted.is_empty() {
        return String::new();
    }
    let commands = INSTALL_COMMANDS.iter().enumerate().map(|(system, command)| {
        let packages: Vec<&str> = wanted.iter().map(|packages| packages[system]).collect();
        format!("{command} {}.", packages.join(" "))
    });
    commands.collect::<Vec<String>>().join(" ")
}

/// Arch has no `genisoimage`, and its `mkisofs` takes the same words.
fn tool_here(tool: &str) -> bool {
    if tool == ISO_TOOL { any_iso_maker() } else { on_path(tool) }
}

/// An Ubuntu guest boots whatever this says, so nothing here is a failure: at worst its GPU stays off.
fn check_ubuntu(context: &Context, tools: &[&str]) -> Check {
    const TITLE: &str = "Ubuntu guests";
    let missing: Vec<&str> = tools.iter().copied().filter(|tool| !tool_here(tool)).collect();
    if !missing.is_empty() {
        let text = format!("Missing: {}.", missing.join(", "));
        return Check::new(TITLE, CheckState::Warning, text, UBUNTU_TOOLS_FIX);
    }
    let version = sysfs_text(&context.driver_version_file);
    if find_cards(context).is_empty() && !amd_cards(context).is_empty() {
        return Check::ok(
            TITLE,
            "They install by themselves, with Mesa on the AMD card. The GPU is a preview.",
        );
    }
    let refused = if version.is_empty() {
        Some("The NVIDIA driver is not loaded.".to_owned())
    } else {
        branch_refusal(&version)
    };
    if let Some(reason) = refused {
        return Check::new(TITLE, CheckState::Warning, "They boot, with no GPU.", reason);
    }
    let text = "They install by themselves. The GPU is a preview.";
    match untested_warning(&version) {
        Some(warning) => Check::new(TITLE, CheckState::Warning, text, warning),
        None => Check::ok(TITLE, text),
    }
}

/// Judges what this PC's RAM leaves a GPU machine, with no other VM running.
fn judge_ram(offer: &RamOffer) -> Check {
    const TITLE: &str = "Memory";
    let least = u64::from(MIN_RAM_GIB);
    let text = offer.explanation(least);
    if offer.limit_gib() < least {
        Check::new(TITLE, CheckState::Failed, text, "A GPU machine can't start on this PC.")
    } else if offer.tight(least) {
        let fix = format!(
            "Give the machine {least} GiB, and close other programs before it starts. It won't start while the \
             PC is using too much."
        );
        Check::new(TITLE, CheckState::Warning, text, fix)
    } else if offer.limit_gib() < WANTED_RAM_GIB {
        let fix = format!(
            "A new Windows machine gets {WANTED_RAM_GIB} GiB unless it's given less, so give it {} GiB or less.",
            offer.limit_gib()
        );
        Check::new(TITLE, CheckState::Warning, text, fix)
    } else {
        Check::ok(TITLE, text)
    }
}

fn check_ram(context: &Context) -> Check {
    judge_ram(&RamOffer::new(total_ram(context), 0, host_use(context)))
}

/// The nearest folder that exists.
pub fn existing_parent(path: &Path) -> PathBuf {
    path.ancestors().find(|folder| folder.exists()).unwrap_or(Path::new("/")).to_owned()
}

/// Judges the disk: `room` is what is free in `place`. Only a new Windows machine needs that much, so
/// with one made already, too little is a warning.
fn judge_disk(room: f64, place: &Path, windows_made: bool) -> Check {
    const TITLE: &str = "Free disk";
    let need = INSTALL_ROOM_GIB + DRIVER_ROOM_GIB;
    let text = format!("{room:.0} GiB free in {}.", place.display());
    if room >= need as f64 {
        return Check::ok(TITLE, text);
    }
    if windows_made {
        let fix = format!("A new Windows machine needs {need} GiB. The ones made already still start.");
        return Check::new(TITLE, CheckState::Warning, text, fix);
    }
    let fix = format!("A Windows machine needs {need} GiB. Free some space there.");
    Check::new(TITLE, CheckState::Failed, text, fix)
}

fn check_disk(context: &Context) -> Check {
    let store = &context.paths.store;
    let place = existing_parent(store);
    if access(&place, Access::WRITE_OK).is_err() {
        let fix = format!("Make {} and give it to this user.", store.display());
        return Check::new(
            "Free disk",
            CheckState::Failed,
            format!("This user cannot write to {}.", place.display()),
            fix,
        );
    }
    let windows_made = load_all(context).0.iter().any(|machine| machine.kind == Kind::Windows);
    judge_disk(free_gib(&place).unwrap_or(0.0), &place, windows_made)
}

pub fn check_pc(context: &Context) -> Vec<Check> {
    let mut checks = check_cards(context);
    checks.extend(check_render_nodes(context));
    checks.extend(nvidia_checks(context));
    checks.push(check_kvm(context));
    checks.extend(check_jail(context));
    checks.extend(check_amd_memory(context));
    checks.extend([check_qemu(context), check_tools(context, &TOOLS)]);
    checks.extend(check_swtpm_profile(context));
    checks.extend([check_ubuntu(context, &UBUNTU_TOOLS), check_ram(context), check_disk(context)]);
    checks
}

/// The branches the NVIDIA backend has a profile for, which a Windows guest can run on. Linux guests
/// forward the driver's own calls, and know only the branches in `driver_versions`.
fn windows_host_branches() -> Vec<&'static str> {
    BRANCHES.iter().map(|branch| branch.name).collect()
}

/// A host driver on a branch this build has no profile for runs nothing on the card, whatever else is
/// right, so the GPU's verdict needs this as well as the version check above.
fn check_driver_branch(context: &Context) -> Option<Check> {
    const TITLE: &str = "Host driver branch";
    let version = sysfs_text(&context.driver_version_file);
    let refusal = Some(version)
        .filter(|text| !text.is_empty())
        .and_then(|text| branch_refusal_among(&text, &windows_host_branches()))?;
    Some(Check::new(TITLE, CheckState::Failed, refusal, BRANCH_FIX).about(Part::Nvidia))
}

/// What an installer asks before it has put anything on this PC: only what no install can bring, so no
/// tools and no QEMU. The checks for room say what a machine will need, and don't decide.
pub struct HostReport {
    pub checks: Vec<Check>,
    /// Whether this PC can run a GPU machine on either maker's card, as far as the host can say.
    pub gpu: bool,
}

pub fn check_host(context: &Context) -> HostReport {
    let mut deciding = check_cards(context);
    deciding.extend(check_render_nodes(context));
    if !find_cards(context).is_empty() {
        deciding.push(check_host_driver(context).about(Part::Nvidia));
    }
    deciding.push(check_kvm(context));
    deciding.extend(check_jail(context));
    deciding.extend(check_driver_branch(context).filter(|_| !find_cards(context).is_empty()));
    let gpu = gpu_verdict(&deciding).any();
    deciding.extend(check_amd_memory(context));
    deciding.extend([check_ram(context), check_disk(context)]);
    HostReport { checks: deciding, gpu }
}

#[cfg(test)]
#[path = "checks_tests.rs"]
mod tests;
