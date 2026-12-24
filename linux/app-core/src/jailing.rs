//! Whether a GPU machine starts jailed, and what its row says about that.
//!
//! The jail with no namespaces, Landlock and seccomp, needs nothing an unprivileged user lacks on
//! the distros named in the README, so without it a start is refused, unless the user has allowed
//! that machine to start with no jail. bubblewrap's namespaces go around QEMU as well where the PC
//! allows them, and a PC that doesn't still starts, with a line on the row. Nothing starts unjailed
//! without the row saying so.

use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::linux::forwarding::sandbox_runs;
use crate::machine::Machine;
use crate::vm_args::{QemuJail, VmPlan};
use guesthouse_jail::Support;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const LAUNCHER: &str = "guesthouse-jail";
/// The row's line about the jail, in the run folder. Empty or missing is a whole jail.
pub(crate) const NOTE_FILE: &str = "jail-note";
/// What the row says when Landlock and seccomp are on, without namespaces around the VM.
pub(crate) const WITHOUT_NAMESPACES: &str =
    "Jailed, without namespaces: bubblewrap can't make them on this PC.";
const CHECK_SECONDS: &str = "10";
/// QEMU only knows `-sandbox` if it was built with seccomp, and it stops at `-version` either way.
const SANDBOX_QUESTION: [&str; 3] = ["-sandbox", "on", "-version"];
const SOUND_SOCKET: &str = "pipewire-0";
const SOUND_FOLDER_VARIABLES: [&str; 2] = ["PIPEWIRE_RUNTIME_DIR", "XDG_RUNTIME_DIR"];
/// Landlock's ABI that can hold pathname sockets, such as the session bus, out of reach.
const SOCKETS_BY_PATH_ABI: u32 = 9;
/// The ABIs that brought the parts a jail holds in namespaces too, as they share the PC's network
/// and processes: TCP ports, abstract sockets and signals, and UDP ports.
const TCP_ABI: u32 = 4;
const SCOPE_ABI: u32 = 6;
const UDP_ABI: u32 = 10;
const ALLOW_HINT: &str = "To start this machine anyway, turn on \"Start without a jail\" in its \
                          settings, and it will say so while it runs.";

/// What this PC offers a jail, found at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub support: Support,
    pub namespaces: bool,
    pub direct_namespaces: bool,
    pub qemu_sandbox: bool,
    pub sound_socket: Option<PathBuf>,
}

impl Offer {
    /// A PC with nothing to offer: no Landlock, no seccomp, no namespaces.
    pub fn nothing() -> Self {
        Self {
            support: Support { landlock_abi: 0, seccomp: false },
            namespaces: false,
            direct_namespaces: false,
            qemu_sandbox: false,
            sound_socket: None,
        }
    }

    /// Asks this PC. Takes a moment, as it runs bubblewrap and QEMU once each.
    pub fn here(plan: &VmPlan) -> Self {
        Self {
            support: Support::probe(),
            namespaces: sandbox_runs(),
            direct_namespaces: guesthouse_jail::unprivileged_namespaces(),
            qemu_sandbox: has_sandbox(&plan.qemu),
            sound_socket: plan.sound.as_ref().and_then(|_| sound_socket()),
        }
    }
}

fn has_sandbox(qemu: &Path) -> bool {
    let mut question = Command::new("timeout");
    question.arg(CHECK_SECONDS).arg(qemu).args(SANDBOX_QUESTION);
    let quiet = question.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    quiet.status().is_ok_and(|status| status.success())
}

fn sound_socket() -> Option<PathBuf> {
    let folder = SOUND_FOLDER_VARIABLES
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))?;
    Some(Path::new(&folder).join(SOUND_SOCKET)).filter(|socket| socket.exists())
}

/// What a start does about the jail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub qemu: Option<QemuJail>,
    pub daemon_jailed: bool,
    /// The row's line, empty for a whole jail.
    pub note: String,
}

fn without_namespaces(plan: &VmPlan, landlock_abi: u32) -> String {
    let mut note = WITHOUT_NAMESPACES.to_owned();
    // Namespaces hide the session bus and the rest. Without them, only a newer Landlock can, or
    // QEMU getting its sockets from the launcher, which it can't with sound.
    if landlock_abi < SOCKETS_BY_PATH_ABI && !plan.can_pass_unix_sockets() {
        note += " This kernel can't keep QEMU from your desktop's sockets without them.";
    }
    note
}

/// What this kernel's Landlock leaves out of what this machine's jail would hold, in words.
fn short_of(plan: &VmPlan, landlock_abi: u32) -> Vec<&'static str> {
    let parts = [
        (landlock_abi < TCP_ABI, "TCP ports"),
        (landlock_abi < SCOPE_ABI, "abstract sockets and signals"),
        (landlock_abi < UDP_ABI && plan.jail_holds_udp(), "UDP ports"),
    ];
    parts.iter().filter(|(short, _)| *short).map(|(_, words)| *words).collect()
}

pub(crate) fn with_what_it_lacks(note: String, plan: &VmPlan, landlock_abi: u32) -> String {
    let short = short_of(plan, landlock_abi);
    if short.is_empty() {
        return note;
    }
    let lacks = format!("This kernel's Landlock can't hold back {}.", short.join(", "));
    if note.is_empty() { format!("Jailed. {lacks}") } else { format!("{note} {lacks}") }
}

/// Decides, or refuses the start with the reason and what to do about it.
pub fn choose(context: &Context, machine: &Machine, plan: &VmPlan, offer: &Offer) -> Result<Choice> {
    decide(context, machine, plan, offer).map_err(|reason| {
        Failure(format!("The VM did not start, as it can't be jailed: {reason} {ALLOW_HINT}"))
    })
}

/// What the forwarded GPU's start says when there's no jail to be had. The VM still starts.
pub fn gpu_refusal(reason: &str) -> String {
    format!(
        "QEMU can't be jailed here, and the GPU only goes to a jailed QEMU: {reason} To have the GPU \
         anyway, turn on \"Start without a jail\" in the machine's settings, and it will say so while it runs."
    )
}

/// Decides, or says why a jail can't be had.
pub fn decide(
    context: &Context,
    machine: &Machine,
    plan: &VmPlan,
    offer: &Offer,
) -> std::result::Result<Choice, &'static str> {
    if let Some(reason) = offer.support.refusal() {
        if !machine.start_without_jail {
            return Err(reason);
        }
        return Ok(Choice { qemu: None, daemon_jailed: false, note: format!("Not jailed: {reason}") });
    }
    let jail = QemuJail {
        launcher: context.paths.binary(LAUNCHER),
        namespaces: offer.namespaces,
        qemu_sandbox: offer.qemu_sandbox,
        sound_socket: offer.sound_socket.clone(),
        backing_files: Vec::new(),
    };
    let note = if plan.in_namespaces(&jail) {
        String::new()
    } else {
        without_namespaces(plan, offer.support.landlock_abi)
    };
    let note = with_what_it_lacks(note, plan, offer.support.landlock_abi);
    Ok(Choice { qemu: Some(jail), daemon_jailed: true, note })
}

/// Where the note is kept: in the app's notes folder beside the run folder, which no jail is given,
/// as it is the app's own word about the jail.
pub(crate) fn note_path(run_folder: &Path) -> std::path::PathBuf {
    crate::paths::notes_beside(run_folder).join(NOTE_FILE)
}

pub fn write_note(run_folder: &Path, note: &str) -> std::io::Result<()> {
    crate::context::make_private_folder(&crate::paths::notes_beside(run_folder))?;
    fs::write(note_path(run_folder), note)
}

/// The row's line, if the running machine's jail has one.
pub fn read_note(run_folder: &Path) -> Option<String> {
    let note = guesthouse_daemon::note_file::read_capped(&note_path(run_folder))?;
    Some(note.trim().to_owned()).filter(|note| !note.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::Mode;
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};
    use crate::vm_args::Boot;

    fn offer(landlock_abi: u32, namespaces: bool) -> Offer {
        Offer {
            support: Support { landlock_abi, seccomp: true },
            namespaces,
            qemu_sandbox: true,
            ..Offer::nothing()
        }
    }

    fn choose_for(machine: &Machine, offer: &Offer) -> Result<Choice> {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let plan = VmPlan::new(&context, machine, Boot::Gpu, slots::first(), 0);
        choose(&context, machine, &plan, offer)
    }

    fn windows() -> Machine {
        Machine::new("win", "Win", "/m/disk.qcow2", "/m/vars.fd")
    }

    #[test]
    fn a_whole_jail_has_nothing_to_say() {
        let choice = choose_for(&windows(), &offer(10, true)).unwrap();
        assert!(choice.daemon_jailed && choice.qemu.as_ref().unwrap().namespaces);
        assert_eq!(choice.note, "");
        assert!(choice.qemu.unwrap().launcher.ends_with(LAUNCHER));
    }

    #[test]
    fn no_landlock_refuses_and_says_how_to_start_anyway() {
        let refused = choose_for(&windows(), &offer(0, true)).unwrap_err();
        assert!(
            refused.0.contains("Landlock") && refused.0.contains("Start without a jail"),
            "{}",
            refused.0
        );
        let allowed = Machine { start_without_jail: true, ..windows() };
        let choice = choose_for(&allowed, &offer(0, true)).unwrap();
        assert_eq!((choice.qemu, choice.daemon_jailed), (None, false));
        assert!(choice.note.starts_with("Not jailed: "), "{}", choice.note);
    }

    #[test]
    fn no_namespaces_still_starts_and_says_so() {
        let choice = choose_for(&windows(), &offer(10, false)).unwrap();
        assert!(choice.qemu.is_some());
        assert_eq!(choice.note, "Jailed, without namespaces: bubblewrap can't make them on this PC.");
        let quiet = choose_for(&windows(), &offer(4, false)).unwrap();
        assert!(
            !quiet.note.contains("desktop's sockets"),
            "with no sound QEMU makes no sockets: {}",
            quiet.note
        );
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let plan = VmPlan::new(&context, &windows(), Boot::Gpu, slots::first(), 0);
        let with_sound = VmPlan { sound: Some(crate::vm_args::Sound { sink: None }), ..plan };
        let loud = choose(&context, &windows(), &with_sound, &offer(4, false)).unwrap();
        assert!(loud.note.contains("desktop's sockets"), "{}", loud.note);
    }

    #[test]
    fn the_forwarded_gpu_without_namespaces_is_kept_from_the_desktops_sockets_too() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let ubuntu = Machine { kind: crate::machine::Kind::Linux, ..windows() };
        let boot = Boot::Ubuntu(crate::vm_args::UbuntuBoot::WithGpu {
            image: "/store/driver.iso".into(),
            allow_list: "/p/linux/allow.txt".into(),
            sensor_daemon: "/p/qemu/nvfwd-sensord".into(),
            card: crate::linux::card::ForwardedCard {
                pci: "0000:02:00.0".into(),
                minor: 0,
                render_node: None,
                memory_mib: None,
            },
        });
        let plan = VmPlan::new(&context, &ubuntu, boot, slots::first(), 0);
        let choice = choose(&context, &ubuntu, &plan, &offer(4, false)).unwrap();
        assert!(
            choice.note.starts_with("Jailed, without namespaces: bubblewrap can't make them on this PC.")
        );
        assert!(!choice.note.contains("desktop's sockets"), "{}", choice.note);
    }

    #[test]
    fn a_bridged_machine_has_the_whole_jail() {
        let bridged = Machine { network_mode: Mode::Bridged, ..windows() };
        let choice = choose_for(&bridged, &offer(10, true)).unwrap();
        assert!(choice.qemu.unwrap().namespaces);
        assert_eq!(choice.note, "");
    }

    #[test]
    fn passt_has_the_whole_jail() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = windows();
        let plan = VmPlan::new(&context, &machine, Boot::Gpu, slots::first(), 0);
        let plan =
            VmPlan { network: crate::vm_args::NetworkPlan { passt: true, ..plan.network.clone() }, ..plan };
        let choice = choose(&context, &machine, &plan, &offer(10, true)).unwrap();
        assert!(choice.daemon_jailed && choice.qemu.unwrap().namespaces);
        assert_eq!(choice.note, "");
    }

    #[test]
    fn the_row_names_what_the_kernels_landlock_leaves_out_of_this_machines_jail() {
        let bridged = Machine { network_mode: Mode::Bridged, ..windows() };
        let note = choose_for(&bridged, &offer(7, true)).unwrap().note;
        assert_eq!(note, "Jailed. This kernel's Landlock can't hold back UDP ports.");
        assert_eq!(choose_for(&windows(), &offer(7, true)).unwrap().note, "", "NAT holds no UDP port");
        let old = choose_for(&windows(), &offer(5, true)).unwrap().note;
        assert_eq!(old, "Jailed. This kernel's Landlock can't hold back abstract sockets and signals.");
        let older = choose_for(&bridged, &offer(3, false)).unwrap().note;
        assert!(older.starts_with("Jailed, without namespaces"), "{older}");
        assert!(
            older.ends_with("can't hold back TCP ports, abstract sockets and signals, UDP ports."),
            "{older}"
        );
    }

    #[test]
    fn the_note_is_read_back_and_an_empty_one_is_none() {
        let scratch = Scratch::new();
        let folder = scratch.path("run");
        fs::create_dir_all(crate::paths::notes_beside(&folder)).unwrap();
        assert_eq!(read_note(&folder), None);
        write_note(&folder, "").unwrap();
        assert_eq!(read_note(&folder), None);
        write_note(&folder, "Not jailed: no Landlock").unwrap();
        assert!(!folder.join(NOTE_FILE).exists(), "the run folder is the jailed programs' to write in");
        assert!(note_path(&folder).is_file());
        fs::write(note_path(&folder), "x".repeat(1 << 20)).unwrap();
        assert!(read_note(&folder).unwrap().len() <= 4096, "a note is read only as far as a note goes");
        write_note(&folder, "Not jailed: no Landlock").unwrap();
        assert_eq!(read_note(&folder).as_deref(), Some("Not jailed: no Landlock"));
    }
}
